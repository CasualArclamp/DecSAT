// made for the narrow Inmarsat forward bearer (F80T1Q4B)
//! F80T1Q-4B front end + framing: QPSK, 33.6 kBd, ~42 kHz, 80 ms frames.
//!
//! ETSI TS 102 744-2-1 (Family SL / Inmarsat IAI-2), Table 5.10 narrow row.
//! The existing `decsat-bgan` targets the wide bearer F80T4.5X-8B (16-QAM,
//! 151.2 kBd, 8 blocks). This module is the 33.6 kBd QPSK sibling. Its job,
//! for now, is to LOCK the signal and emit the symbols with the right framing
//! (UW, pilots, 4x640 data blocks); the turbo/scrambler stage can reuse the
//! wide bearer's `turbo.rs`/`frame.rs` once the Annex-C tables for this
//! bearer are supplied.
//!
//! Validated against a real 16 s capture (VFO 1532.1233 MHz, 113778 S/s):
//! UW = L8, 203/204 frames locked, clean 4-point QPSK, CFO 84 Hz, 28.8 ppm.
//!
//! Chain (reuses `frontend::FrontEnd`, which must expose `new_rs(fs_in, rs)`):
//!   IQ -> resample 4 sps -> carrier NCO -> RRC -> AGC -> Gardner -> symbols
//!      -> folded differential UW search (BPSK on the I=Q diagonal)
//!      -> per-frame derotate (UW phase + 11-pilot linear-phase fit)

use crate::frame::C32;
use crate::frontend::FrontEnd;
use num_complex::Complex32;

/// Table 5.10, narrow bearer. 40 + 88 + 2560 = 2688 = 80 ms * 33.6 kBd;
/// 88 pilots each after 29 data symbols, then 8 trailing data; 4 x 640 data.
pub struct NarrowBearer {
    pub rs: f64,
    pub mos: usize,
    pub uw_syms: usize,
    pub pilots: usize,
    pub data_gap: usize,
    pub nblocks: usize,
    pub block_syms: usize,
}
pub const F80T1Q4B: NarrowBearer = NarrowBearer {
    rs: 33_600.0,
    mos: 2688,
    uw_syms: 40,
    pilots: 88,
    data_gap: 29,
    nblocks: 4,
    block_syms: 640,
};
pub const ROLLOFF: f64 = 0.25;
/// VFO bandwidth for this bearer: 33.6 kBd x (1 + rolloff) is ~42 kHz, with
/// margin. Compare the wide bearer's `spec::BGAN_VFO_BW` of 240 kHz.
pub const F80T1Q_VFO_BW: f64 = 60_000.0;

/// The 40-bit unique words, MSB first (spec::unique_word_hex), as used by the
/// QPSK bearer too: on the I=Q diagonal a bit is one of two antipodal points,
/// so the UW reads as BPSK and is found differentially (carrier-blind).
const UW_HEX: [(&str, u64); 15] = [
    ("L8", 0xE4564ADABD), ("L7", 0xBED8B3EAD2), ("L6", 0xF2F5F496A6), ("L5", 0xC91136428A),
    ("L4", 0xF9A42BB1AB), ("L3", 0xD4E357299C), ("L2", 0x4CB9D9D174), ("L1", 0x6AAF7A6E4E),
    ("R", 0xC240E96587), ("H1", 0x514BB8BA62), ("H2", 0xB5896CCDDF), ("H3", 0xA87B0DA6C9),
    ("H4", 0x5A1A679D6F), ("H5", 0x61FEA54943), ("H6", 0xA32AD281C4),
];

fn uw_axis(v: u64) -> [f32; 40] {
    let mut a = [0.0f32; 40];
    for (i, o) in a.iter_mut().enumerate() {
        *o = if (v >> (39 - i)) & 1 == 1 { 1.0 } else { -1.0 };
    }
    a
}
/// Differential reference of a UW: dref[i] = a[i+1]*a[i], 39 taps in {+1,-1}.
fn uw_dref(v: u64) -> [f32; 39] {
    let a = uw_axis(v);
    let mut d = [0.0f32; 39];
    for i in 0..39 {
        d[i] = a[i + 1] * a[i];
    }
    d
}

/// Pilot symbol indices inside a frame.
pub fn pilot_indices() -> Vec<usize> {
    (0..F80T1Q4B.pilots)
        .map(|g| F80T1Q4B.uw_syms + g * (F80T1Q4B.data_gap + 1) + F80T1Q4B.data_gap)
        .collect()
}

/// One located frame.
pub struct Frame {
    pub start: usize,      // symbol index of the UW start
    pub level: &'static str,
    pub symbols: Vec<C32>, // MOS symbols, derotated (UW on real axis)
}
impl Frame {
    /// The 4 x 640 QPSK data symbols with the UW and pilots removed.
    pub fn data_symbols(&self) -> Vec<C32> {
        let pil: std::collections::HashSet<usize> = pilot_indices().into_iter().collect();
        self.symbols
            .iter()
            .enumerate()
            .filter(|(i, _)| *i >= F80T1Q4B.uw_syms && !pil.contains(i))
            .map(|(_, s)| *s)
            .collect()
    }
}

/// Differential correlation magnitude of UW `dref` at `pos` in diff stream `d`.
#[inline]
fn corr(d: &[C32], dref: &[f32; 39], pos: usize) -> f32 {
    let mut acc = 0.0f32;
    for i in 0..39 {
        acc += d[pos + i].re * dref[i];
    }
    acc.abs()
}

/// Lock and frame a symbol stream. Returns the located frames (one per 2688),
/// each derotated so the UW lands on the real axis and the pilots are flat.
pub fn frame_symbols(symbols: &[C32]) -> Vec<Frame> {
    let mos = F80T1Q4B.mos;
    if symbols.len() < mos + 1 {
        return Vec::new();
    }
    // normalise to unit power
    let p: f32 = symbols.iter().map(|s| s.norm_sqr()).sum::<f32>() / symbols.len() as f32;
    let g = 1.0 / p.max(1e-12).sqrt();
    let s: Vec<C32> = symbols.iter().map(|v| v * g).collect();
    let d: Vec<C32> = (0..s.len() - 1).map(|k| s[k + 1] * s[k].conj()).collect();

    // pick the dominant level by its peak differential correlation
    let drefs: Vec<(&str, [f32; 39])> = UW_HEX.iter().map(|(n, v)| (*n, uw_dref(*v))).collect();
    let (mut best_lvl, mut best_peak, mut best_c) = ("L8", 0.0f32, Vec::new());
    for (name, dr) in &drefs {
        let c: Vec<f32> = (0..d.len() - 39).map(|p| corr(&d, dr, p)).collect();
        let pk = c.iter().cloned().fold(0.0, f32::max);
        if pk > best_peak {
            best_peak = pk;
            best_lvl = name;
            best_c = c;
        }
    }
    // cluster peaks above 45 % of max into frame starts
    let thr = best_peak * 0.45;
    let axis = uw_axis(UW_HEX.iter().find(|(n, _)| *n == best_lvl).unwrap().1);
    let pil = pilot_indices();
    let mut frames = Vec::new();
    let mut i = 0usize;
    while i < best_c.len() {
        if best_c[i] <= thr {
            i += 1;
            continue;
        }
        let (mut j, mut top, mut at) = (i, best_c[i], i);
        while j + 1 < best_c.len() && best_c[j + 1] > thr && best_c[j + 1] - best_c[j] <= thr {
            j += 1;
            if best_c[j] > top {
                top = best_c[j];
                at = j;
            }
            if j - i > 10 {
                break;
            }
        }
        if at + mos <= s.len() {
            frames.push(derotate(&s[at..at + mos], &axis, &pil, best_lvl, at));
        }
        i = j + 1;
    }
    frames
}

/// Derotate one frame: absolute phase from the UW (BPSK), then a linear phase
/// ramp from the 88 pilots (residual carrier within the frame).
fn derotate(fr: &[C32], axis: &[f32; 40], pil: &[usize], level: &'static str, start: usize) -> Frame {
    let mut acc = Complex32::new(0.0, 0.0);
    for i in 0..40 {
        acc += fr[i] * axis[i];
    }
    let ph = acc.arg();
    let r = Complex32::from_polar(1.0, -ph);
    let f2: Vec<C32> = fr.iter().map(|v| v * r).collect();
    // linear fit of pilot phase vs index
    let sgn = {
        let m: f32 = pil.iter().map(|&k| f2[k].re).sum::<f32>();
        if m >= 0.0 { 1.0 } else { -1.0 }
    };
    let (n, mut sx, mut sy, mut sxx, mut sxy) = (pil.len() as f32, 0.0, 0.0, 0.0, 0.0);
    let mut prev = 0.0f32;
    for (m, &k) in pil.iter().enumerate() {
        let mut a = (f2[k] * sgn).arg();
        if m > 0 {
            while a - prev > std::f32::consts::PI { a -= 2.0 * std::f32::consts::PI; }
            while a - prev < -std::f32::consts::PI { a += 2.0 * std::f32::consts::PI; }
        }
        prev = a;
        let x = k as f32;
        sx += x; sy += a; sxx += x * x; sxy += x * a;
    }
    let slope = (n * sxy - sx * sy) / (n * sxx - sx * sx);
    let inter = (sy - slope * sx) / n;
    let symbols: Vec<C32> = f2
        .iter()
        .enumerate()
        .map(|(i, v)| v * Complex32::from_polar(1.0, -(slope * i as f32 + inter)))
        .collect();
    Frame { start, level, symbols }
}

/// End-to-end batch helper: baseband IQ at `fs_in` -> framed symbols.
pub fn decode_iq(iq: &[C32], fs_in: f64) -> Vec<Frame> {
    let mut fe = FrontEnd::new_rs(fs_in, F80T1Q4B.rs);
    let mut sym = Vec::new();
    for ch in iq.chunks(8192) {
        fe.push(ch, &mut sym);
    }
    frame_symbols(&sym)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_layout_adds_up() {
        let b = &F80T1Q4B;
        // 40 UW + 88*(29 data + 1 pilot) + 8 trailing data = 2688
        assert_eq!(b.uw_syms + b.pilots * (b.data_gap + 1) + 8, b.mos);
        // data (de-piloted) = 4 blocks of 640
        assert_eq!(b.mos - b.uw_syms - b.pilots, b.nblocks * b.block_syms);
    }

    #[test]
    fn eighty_eight_pilots_every_thirtieth() {
        let p = pilot_indices();
        assert_eq!(p.len(), F80T1Q4B.pilots);
        assert_eq!(p[0], 69);
        for w in p.windows(2) {
            assert_eq!(w[1] - w[0], F80T1Q4B.data_gap + 1);
        }
    }

    #[test]
    fn uw_is_bpsk_differential() {
        // the differential of a {+1,-1} sequence is itself in {+1,-1}
        let d = uw_dref(0xE4564ADABD); // L8
        assert!(d.iter().all(|&v| v == 1.0 || v == -1.0));
    }
}
