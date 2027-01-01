// made for the narrow Inmarsat forward bearer (F80T1Q-1B / -4B) by Sinager;
// frame sync and phase reworked by CasualArclamp
//! F80T1Q framing: QPSK, 33.6 kBd, ~42 kHz, 80 ms frames (ETSI TS 102 744-2-1,
//! Table 5.10). The sibling of the wide bearer F80T4.5X-8B (16-QAM, 151.2 kBd,
//! 8 blocks) that the rest of this crate receives.
//!
//! ```text
//! IQ -> FrontEnd (4 sps, carrier NCO, RRC, AGC, Gardner) -> symbols
//!    -> differential UW search folded over the frames, all nine levels
//!    -> carrier offset from the UW, per frame level from the UW
//!    -> per frame phase: UW, then a linear fit through the 88 pilots
//! ```
//!
//! The data, the UW and the pilots share one QPSK constellation, whose points
//! lie on the diagonals (Figure 5.7). The UW uses two of them, 00 (+,+) for a
//! 0 and 11 (-,-) for a 1 (Figure 5.16), and a pilot is the upper right one
//! (clause 5.3.5). So the UW settles the phase fully: no rotation is left to
//! guess, and only a spectrum turned over on its way here has to be tried
//! (see [`Frame::data_symbols`]).

use crate::frame::{self, C32};
use crate::frontend::FrontEnd;
use std::f32::consts::{FRAC_1_SQRT_2, PI};

/// Table 5.10, both F80T1Q rows. 40 + 88 + 2560 = 2688 = 80 ms * 33.6 kBd;
/// 88 pilots each after 29 data symbols, then 8 trailing data symbols.
pub struct NarrowBearer {
    pub rs: f64,
    pub mos: usize,
    pub uw_syms: usize,
    pub pilots: usize,
    pub data_gap: usize,
}
pub const F80T1Q: NarrowBearer = NarrowBearer {
    rs: 33_600.0,
    mos: 2688,
    uw_syms: 40,
    pilots: 88,
    data_gap: 29,
};
/// Data symbols in a frame: one block (1B) or four of 640 (4B).
pub const DATA_SYMS: usize = F80T1Q.mos - F80T1Q.uw_syms - F80T1Q.pilots;
/// VFO bandwidth for this bearer: 33.6 kBd x 1.25 is 42 kHz, with margin.
/// Compare the wide bearer's `spec::BGAN_VFO_BW` of 240 kHz.
pub const F80T1Q_VFO_BW: f64 = 60_000.0;

/// The coding levels F80T1Q has (the Annex C tables), strongest code first.
/// `R` is spelled `RE` in the file names.
pub const Q_LEVELS: [&str; 9] = ["L8", "L7", "L6", "L5", "L4", "L3", "L2", "L1", "R"];

const MOS: usize = F80T1Q.mos;
const UW: usize = F80T1Q.uw_syms;
/// Frames the sync folds over: fewer leave noise peaks too high.
pub const SYNC_FRAMES: usize = 8;
/// How far the folded UW correlation must stand above its own mean (both on
/// a 0..1 scale). See the tests `noise_has_no_sync` and `sync_at_low_snr`.
const SYNC_RISE: f32 = 0.13;

/// Pilot symbol indices inside a frame.
pub fn pilot_indices() -> impl Iterator<Item = usize> {
    (0..F80T1Q.pilots).map(|g| UW + g * (F80T1Q.data_gap + 1) + F80T1Q.data_gap)
}

/// UW bit as a sign on the I=Q diagonal: 0 -> +1, 1 -> -1 (Figure 5.16).
fn uw_signs(level: &str) -> [f32; UW] {
    frame::uw_bits(level).map(|b| if b == 0 { 1.0 } else { -1.0 })
}

/// One located frame.
pub struct Frame {
    /// Symbol index of the UW start.
    pub start: usize,
    /// The UW's level, which is that of the first FEC block (clause 5.3.4.0).
    pub level: &'static str,
    /// All 2688 symbols, in the constellation of Figure 5.7, unit amplitude.
    pub symbols: Vec<C32>,
    /// Es/N0 from the 128 known symbols.
    pub esn0_db: f32,
}

impl Frame {
    /// The data symbols in order, UW and pilots removed. `inverted` undoes a
    /// spectrum turned over on its way here: with the UW on the diagonal
    /// that is a mirror in the I=Q line, so I and Q change places.
    pub fn data_symbols(&self, inverted: bool) -> Vec<C32> {
        let gap = F80T1Q.data_gap;
        self.symbols[UW..]
            .iter()
            .enumerate()
            // every 30th is a pilot; the 8 after the last one are data
            .filter(|(i, _)| i % (gap + 1) != gap)
            .map(|(_, s)| if inverted { C32::new(s.im, s.re) } else { *s })
            .collect()
    }
}

/// Where the frames start in a symbol buffer.
#[derive(Debug, Clone, Copy)]
pub struct Sync {
    /// UW start, modulo a frame, symbols from the buffer's start.
    pub offset: usize,
    /// Carrier offset left in the symbols, Hz.
    pub cfo_hz: f64,
    /// Folded correlation at the peak and away from it, 0..1.
    pub peak: f32,
    pub mean: f32,
}

/// Find the frames in `s` by the UW, differentially (any carrier phase, and
/// an offset up to half the symbol rate). Each frame may have its own level,
/// so the best of the nine UWs is taken per frame and position, then averaged
/// over the frames. Needs [`SYNC_FRAMES`] whole frames. `None` when nothing
/// stands out, as in noise.
pub fn find_sync(s: &[C32]) -> Option<Sync> {
    let nfr = s.len().saturating_sub(UW) / MOS;
    if nfr < SYNC_FRAMES {
        return None;
    }
    let d: Vec<C32> = s.windows(2).map(|w| w[1] * w[0].conj()).collect();
    let refs: Vec<[f32; UW - 1]> = Q_LEVELS
        .iter()
        .map(|l| {
            let a = uw_signs(l);
            std::array::from_fn(|i| a[i + 1] * a[i])
        })
        .collect();
    // the best level's complex correlation, normalised by the magnitudes
    let corr = |pos: usize| -> C32 {
        let w = &d[pos..pos + UW - 1];
        let mag: f32 = w.iter().map(|v| v.norm()).sum::<f32>().max(1e-20);
        let mut best = C32::default();
        for r in &refs {
            let c: C32 = w.iter().zip(r).map(|(v, r)| v * *r).sum();
            if c.norm_sqr() > best.norm_sqr() {
                best = c;
            }
        }
        best / mag
    };
    let mut fold = vec![0.0f32; MOS];
    for (p, f) in fold.iter_mut().enumerate() {
        *f = (0..nfr).map(|k| corr(k * MOS + p).norm()).sum::<f32>() / nfr as f32;
    }
    let (offset, &peak) = fold.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1))?;
    let mean = fold.iter().sum::<f32>() / MOS as f32;
    if peak - mean < SYNC_RISE {
        return None;
    }
    // the correlation's angle is the carrier's turn in one symbol
    let turn: C32 = (0..nfr).map(|k| corr(k * MOS + offset)).sum();
    let coarse = turn.arg() / (2.0 * PI);
    // good to a few hundred Hz at low Es/N0; from one pilot to the next, over
    // all the frames, it is good to a few (and unambiguous to +-560)
    let gap = F80T1Q.data_gap + 1;
    let back = C32::from_polar(1.0, -2.0 * PI * (coarse * gap as f32).fract());
    let fine: C32 = (0..nfr)
        .flat_map(|k| pilot_indices().skip(1).map(move |i| k * MOS + offset + i))
        .filter(|&i| i < s.len())
        .map(|i| s[i] * s[i - gap].conj() * back)
        .sum();
    let turns = coarse + fine.arg() / (2.0 * PI * gap as f32);
    Some(Sync {
        offset,
        cfo_hz: turns as f64 * F80T1Q.rs,
        peak,
        mean,
    })
}

/// Cut one frame out at `start` and put it in the constellation of Figure 5.7.
pub fn take_frame(s: &[C32], start: usize, cfo_hz: f64) -> Option<Frame> {
    let raw = s.get(start..start + MOS)?;
    let w = -2.0 * std::f64::consts::PI * cfo_hz / F80T1Q.rs;
    let mut x: Vec<C32> = raw
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let (sn, c) = (w * i as f64).sin_cos();
            v * C32::new(c as f32, sn as f32)
        })
        .collect();
    // level: the UW that fits best, and with it the phase at the UW
    let (level, sum) = Q_LEVELS
        .iter()
        .map(|l| {
            let c: C32 = x.iter().zip(uw_signs(l)).map(|(v, a)| v * a).sum();
            (*l, c)
        })
        .max_by(|a, b| a.1.norm_sqr().total_cmp(&b.1.norm_sqr()))?;
    let signs = uw_signs(level);
    // (index, symbol on the real axis) of everything known in the frame
    let known = |x: &[C32]| -> Vec<(f32, C32)> {
        let uw = (0..UW).map(|i| (i as f32, x[i] * signs[i]));
        uw.chain(pilot_indices().map(|i| (i as f32, x[i])))
            .collect()
    };
    let back = C32::from_polar(1.0, -sum.arg());
    for v in &mut x {
        *v *= back;
    }
    // A residual offset turns the phase along the frame. Take the slope from
    // pilots four apart (+-140 Hz), then fit a line through what is left: a
    // pilot alone is too noisy at low Es/N0 to unwrap one to the next.
    let pil: Vec<usize> = pilot_indices().collect();
    let lag = 4;
    let step: C32 = (lag..pil.len())
        .map(|k| x[pil[k]] * x[pil[k - lag]].conj())
        .sum();
    let slope = step.arg() / (lag * (F80T1Q.data_gap + 1)) as f32;
    for (i, v) in x.iter_mut().enumerate() {
        *v *= C32::from_polar(1.0, -slope * (i as f32 - UW as f32 / 2.0));
    }
    let k = known(&x);
    // phase per quarter of the frame, then a least-squares line through them
    let pts: Vec<(f32, f32)> = k
        .chunks(k.len() / 4)
        .map(|c| {
            let z: C32 = c.iter().map(|v| v.1).sum();
            (c.iter().map(|v| v.0).sum::<f32>() / c.len() as f32, z.arg())
        })
        .collect();
    let n = pts.len() as f32;
    let (mx, my) = (
        pts.iter().map(|p| p.0).sum::<f32>() / n,
        pts.iter().map(|p| p.1).sum::<f32>() / n,
    );
    let sxx: f32 = pts.iter().map(|p| (p.0 - mx).powi(2)).sum();
    let sxy: f32 = pts.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum();
    let b = sxy / sxx;
    for (i, v) in x.iter_mut().enumerate() {
        *v *= C32::from_polar(1.0, -(my + b * (i as f32 - mx)));
    }
    // amplitude and noise from the known symbols
    let k = known(&x);
    let n = k.len() as f32;
    let amp = (k.iter().map(|v| v.1.re).sum::<f32>() / n).max(1e-9);
    let noise = k.iter().map(|v| (v.1 - amp).norm_sqr()).sum::<f32>() / n;
    // from the real axis back to the diagonal
    let g = C32::new(FRAC_1_SQRT_2, FRAC_1_SQRT_2) / amp;
    for v in &mut x {
        *v *= g;
    }
    Some(Frame {
        start,
        level,
        symbols: x,
        esn0_db: 10.0 * (amp * amp / noise.max(1e-9)).log10(),
    })
}

/// Every frame in a symbol stream. Sync is found again every dozen frames,
/// so samples lost in a recording cost only the frames around the gap.
pub fn frame_symbols(s: &[C32]) -> Vec<Frame> {
    const STEP: usize = MOS * 12;
    let mut out: Vec<Frame> = Vec::new();
    let (mut at, mut next) = (0usize, 0usize);
    while at < s.len() {
        // the last stretch takes the remainder, if it would be too short
        let end = if s.len() - at < 2 * STEP {
            s.len()
        } else {
            at + STEP
        };
        if let Some(y) = find_sync(&s[at..(end + UW).min(s.len())]) {
            let mut p = at + y.offset;
            while p < end {
                if p >= next
                    && let Some(f) = take_frame(s, p, y.cfo_hz)
                {
                    next = p + MOS - MOS / 8;
                    out.push(f);
                }
                p += MOS;
            }
        }
        at = end;
    }
    out
}

/// End-to-end batch helper: baseband IQ at `fs_in` -> frames.
pub fn decode_iq(iq: &[C32], fs_in: f64) -> Vec<Frame> {
    let mut fe = FrontEnd::new_rs(fs_in, F80T1Q.rs);
    let mut sym = Vec::new();
    for ch in iq.chunks(8192) {
        fe.push(ch, &mut sym);
    }
    frame_symbols(&sym)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tx::Rng;

    fn noise(r: &mut Rng, var: f32) -> C32 {
        C32::new(r.gauss() as f32, r.gauss() as f32) * (var / 2.0).sqrt()
    }

    /// Frames of random data at `esn0` dB, turned by `cfo` Hz, from `skip`.
    fn stream(level: &str, n: usize, esn0: f32, cfo: f64, skip: usize, r: &mut Rng) -> Vec<C32> {
        let q = |r: &mut Rng| {
            if r.bit() == 0 {
                FRAC_1_SQRT_2
            } else {
                -FRAC_1_SQRT_2
            }
        };
        let var = 10f32.powf(-esn0 / 10.0);
        let mut s = Vec::new();
        for _ in 0..n {
            let mut f: Vec<C32> = (0..MOS).map(|_| C32::new(q(r), q(r))).collect();
            let p = C32::new(FRAC_1_SQRT_2, FRAC_1_SQRT_2);
            for (v, a) in f.iter_mut().zip(uw_signs(level)) {
                *v = p * a;
            }
            for i in pilot_indices() {
                f[i] = p;
            }
            s.extend(f);
        }
        s.iter()
            .enumerate()
            .skip(skip)
            .map(|(i, v)| {
                let a = 2.0 * std::f64::consts::PI * (cfo / F80T1Q.rs * i as f64).fract();
                v * C32::from_polar(1.0, a as f32 + 1.0) + noise(r, var)
            })
            .collect()
    }

    #[test]
    fn frame_layout_adds_up() {
        let b = &F80T1Q;
        assert_eq!(b.uw_syms + b.pilots * (b.data_gap + 1) + 8, b.mos);
        assert_eq!(DATA_SYMS, 2560);
        let p: Vec<usize> = pilot_indices().collect();
        assert_eq!((p[0], p[87]), (69, 2679));
        // the data are what is neither UW nor pilot
        let f = Frame {
            start: 0,
            level: "L8",
            symbols: (0..MOS).map(|i| C32::new(i as f32, 0.0)).collect(),
            esn0_db: 0.0,
        };
        let d = f.data_symbols(false);
        assert_eq!(d.len(), DATA_SYMS);
        assert!(!d.iter().any(|v| p.contains(&(v.re as usize))));
    }

    #[test]
    fn noise_has_no_sync() {
        let mut r = Rng(0x51_7A11);
        for _ in 0..25 {
            let s: Vec<C32> = (0..MOS * SYNC_FRAMES + UW)
                .map(|_| noise(&mut r, 1.0))
                .collect();
            assert!(find_sync(&s).is_none());
        }
    }

    #[test]
    fn sync_at_low_snr() {
        let mut r = Rng(0xF0_0D);
        for (level, cfo) in [("L8", 0.0), ("L2", 1900.0), ("R", -4000.0)] {
            let s = stream(level, 14, 0.0, cfo, 700, &mut r);
            let y = find_sync(&s).expect("sync");
            assert_eq!(y.offset, MOS - 700);
            assert!((y.cfo_hz - cfo).abs() < 25.0, "{} for {cfo}", y.cfo_hz);
            let f = frame_symbols(&s);
            assert_eq!(f.len(), 13);
            assert!(f.iter().filter(|f| f.level == level).count() >= 12);
        }
    }

    /// The data must land on the diagonals: on the axes, half of the soft
    /// bits would be zero.
    #[test]
    fn data_lie_on_the_diagonals() {
        let mut r = Rng(0xACE);
        let s = stream("L3", 12, 20.0, 260.0, 100, &mut r);
        for f in frame_symbols(&s) {
            assert!((f.esn0_db - 20.0).abs() < 2.5, "{}", f.esn0_db);
            for v in f.data_symbols(false) {
                assert!(v.re.abs() > 0.25 && v.im.abs() > 0.25, "{v}");
            }
        }
    }
}
