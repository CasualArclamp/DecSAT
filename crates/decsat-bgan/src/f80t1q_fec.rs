// made for the narrow Inmarsat forward bearer (F80T1Q4B)
//! FEC for the narrow F80T1Q bearer: QPSK soft demap, de-interleave, turbo
//! decode and descramble, to the block payload.
//!
//! Reuses the bearer-independent parts of the wide-bearer receiver:
//! [`crate::fec::deinterleave`], [`crate::turbo`] (same SRCC) and
//! [`crate::frame::scramble`] (1+X+X^15, 0x6959). Only two things are new for
//! the narrow bearer: the Annex C.2 file carries **two** bits per symbol
//! (QPSK) instead of four (16-QAM), and the demap is the QPSK one.
//!
//! The Annex C tables are ETSI copyright and not in the repo; they load from
//! the same place as the wide bearer (see [`crate::tables`]).

use crate::f80t1q::Frame;
use crate::fec::deinterleave;
use crate::frame::{self, C32};
use crate::tables::{LevelTables, TableError, locate, parse_tci};
use crate::turbo::{TurboDecoder, turbo_encode};

/// Parity-agreement acceptance threshold (same calibration as the wide bearer).
pub const ACCEPT: f32 = 0.70;
const ESCALE: f32 = 0.75;
const NITER: usize = 10;

fn file_level(l: &str) -> String {
    if l == "R" { "RE".into() } else { l.into() }
}

/// Read `D=`, `DF=`, `FECSy=` from a CIPM header line.
fn header_val(text: &str, name: &str) -> Option<usize> {
    for line in text.lines().take(8) {
        let mut rest = line;
        while let Some(i) = rest.find(name) {
            let pre_ok = i == 0 || !rest.as_bytes()[i - 1].is_ascii_alphanumeric();
            let after = &rest[i + name.len()..];
            if pre_ok && after.trim_start().starts_with('=') {
                let v: String = after
                    .trim_start()
                    .trim_start_matches('=')
                    .trim_start()
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect();
                if let Ok(n) = v.parse() {
                    return Some(n);
                }
            }
            rest = &rest[i + name.len()..];
        }
    }
    None
}

/// Parse a QPSK `*_CIPM.TXT` (rows `Symbol I0 Q0 Pattern`, 2-char pattern)
/// into (D, DF, FECSy, packed slots) in the same layout the wide-bearer
/// loader produces, so [`crate::fec::deinterleave`] works unchanged.
pub fn parse_cipm_qpsk(text: &str) -> Result<(usize, usize, usize, Vec<u32>), TableError> {
    let d = header_val(text, "D").ok_or_else(|| TableError::Parse("no D=".into()))?;
    let df = header_val(text, "DF").ok_or_else(|| TableError::Parse("no DF=".into()))?;
    let fecsy = header_val(text, "FECSy").ok_or_else(|| TableError::Parse("no FECSy=".into()))?;
    let mut slots = Vec::with_capacity(fecsy * 2);
    let mut started = false;
    for line in text.lines() {
        let s = line.trim();
        if s.starts_with("---") {
            started = true;
            continue;
        }
        if !started || s.is_empty() || s.starts_with("Total") {
            continue;
        }
        let f: Vec<&str> = s.split_whitespace().collect();
        if f.len() != 4 || f[3].len() != 2 {
            continue;
        }
        for (k, ch) in f[3].bytes().enumerate() {
            let idx: usize = f[1 + k]
                .parse()
                .map_err(|_| TableError::Parse(format!("bad index in {s:?}")))?;
            let kind = match ch {
                b'.' => 0usize,
                b'+' => 1,
                b'-' => 2,
                _ => return Err(TableError::Parse(format!("bad pattern in {s:?}"))),
            };
            let pos = idx
                .checked_sub(kind * df)
                .filter(|&p| p < df)
                .ok_or_else(|| TableError::Parse(format!("index outside its stream: {s:?}")))?;
            slots.push(((kind as u32) << 16) | pos as u32);
        }
    }
    if slots.len() != fecsy * 2 {
        return Err(TableError::Parse(format!(
            "{} slots, expected {}",
            slots.len(),
            fecsy * 2
        )));
    }
    Ok((d, df, fecsy, slots))
}

/// Load the narrow-bearer tables for one coding level (e.g. "L8"), 4B variant.
pub fn load_level(level: &str) -> Result<LevelTables, TableError> {
    load_level_variant(level, "4B")
}

/// Load the tables for one coding level and block variant ("4B" = 4x640, or
/// "1B" = a single 2560-symbol block). F80T1Q-1B and F80T1Q-4B share framing
/// (UW, pilots) but differ only in FEC block structure (Table 5.10).
pub fn load_level_variant(level: &str, variant: &str) -> Result<LevelTables, TableError> {
    let (c1, c2) = locate()?;
    let fl = file_level(level);
    let rd = |p: std::path::PathBuf| {
        std::fs::read_to_string(&p).map_err(|e| TableError::NotFound(format!("{}: {e}", p.display())))
    };
    let tci = rd(c1.join(format!("F80T1Q{fl}_{variant}_TCI.TXT")))?;
    let cipm = rd(c2.join(format!("F80T1Q{fl}_{variant}_CIPM.TXT")))?;
    let perm = parse_tci(&tci)?;
    let (d, df, fecsy, slots) = parse_cipm_qpsk(&cipm)?;
    if perm.len() != df {
        return Err(TableError::Parse(format!(
            "interleaver length {} != DF {df}",
            perm.len()
        )));
    }
    Ok(LevelTables {
        level: level.to_string(),
        d,
        df,
        perm,
        fecsy,
        slots,
    })
}

/// QPSK soft LLRs, 2 per symbol in CIPM slot order (I0, Q0). `rot` applies a
/// multiple of 90 deg and `conj` a reflection, to settle the constellation's
/// discrete orientation. LLR convention L = ln P(0)/P(1) (positive = 0), as
/// in [`crate::turbo`].
fn demap_qpsk(sym: &[C32], rot: u8, conj: bool, out: &mut Vec<f32>) {
    out.clear();
    out.reserve(sym.len() * 2);
    let m2 = sym.iter().map(|s| s.norm_sqr()).sum::<f32>() / sym.len().max(1) as f32;
    let scale = 1.0 / (0.5 * m2 + 1e-9);
    for s in sym {
        let mut v = *s;
        for _ in 0..rot {
            v = C32::new(-v.im, v.re); // * i
        }
        if conj {
            v = v.conj();
        }
        out.push(-scale * v.re);
        out.push(-scale * v.im);
    }
}

/// Present (non-punctured) p / q positions, from the slot table.
fn parity_masks(t: &LevelTables) -> (Vec<bool>, Vec<bool>) {
    let (mut pm, mut qm) = (vec![false; t.df], vec![false; t.df]);
    for i in 0..t.slots.len() {
        let (k, pos) = t.slot(i);
        match k {
            1 => pm[pos] = true,
            2 => qm[pos] = true,
            _ => {}
        }
    }
    (pm, qm)
}

/// One decoded block.
pub struct BlockOut {
    pub level: String,
    pub agreement: f32,
    pub decoded: bool,
    /// Descrambled payload, D bits packed MSB-first (D/8 bytes).
    pub payload: Vec<u8>,
}

fn pack_msb(bits: &[u8]) -> Vec<u8> {
    bits.chunks(8)
        .map(|c| c.iter().enumerate().fold(0u8, |b, (i, &v)| b | (v & 1) << (7 - i)))
        .collect()
}

/// Decode one 640-symbol block at a fixed orientation.
pub fn decode_block(
    sym: &[C32],
    t: &LevelTables,
    rot: u8,
    conj: bool,
    pm: &[bool],
    qm: &[bool],
    dec: &mut TurboDecoder,
    slot_llr: &mut Vec<f32>,
    ls: &mut Vec<f32>,
    lp: &mut Vec<f32>,
    lq: &mut Vec<f32>,
) -> BlockOut {
    demap_qpsk(sym, rot, conj, slot_llr);
    deinterleave(slot_llr, t, ls, lp, lq);
    let (mut bits, mut post) = (Vec::new(), Vec::new());
    dec.decode(ls, lp, lq, &t.perm, NITER, ESCALE, &mut bits, &mut post);
    let info = &bits[..t.d];
    let (_dfb, p, q) = turbo_encode(info, &t.perm);
    let agree = |par: &[u8], llr: &[f32], mask: &[bool]| -> (usize, usize) {
        let (mut ok, mut n) = (0, 0);
        for pos in 0..t.df {
            if mask[pos] {
                n += 1;
                let hard = u8::from(llr[pos] < 0.0);
                ok += usize::from(hard == par[pos]);
            }
        }
        (ok, n)
    };
    let (op, np) = agree(&p, lp, pm);
    let (oq, nq) = agree(&q, lq, qm);
    let ag = 0.5 * (op as f32 / np.max(1) as f32 + oq as f32 / nq.max(1) as f32);
    let payload = pack_msb(&frame::scramble(info));
    BlockOut {
        level: t.level.clone(),
        agreement: ag,
        decoded: ag > ACCEPT,
        payload,
    }
}

/// Pick the constellation orientation (one of 4 rotations x reflection) that
/// decodes best, from a sample of blocks. One setting holds for the whole
/// recording (the front end's per-frame derotation fixes the rest).
fn resolve_orientation(frames: &[Frame], t: &LevelTables, pm: &[bool], qm: &[bool]) -> (u8, bool) {
    let mut dec = TurboDecoder::new();
    let (mut sl, mut ls, mut lp, mut lq) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let bs = if t.fecsy > 0 { t.fecsy } else { 640 };
    let owned: Vec<Vec<C32>> = frames
        .iter()
        .take(6)
        .flat_map(|f| {
            let d = f.data_symbols();
            let nb = d.len() / bs;
            (0..nb).map(move |b| d[b * bs..(b + 1) * bs].to_vec()).collect::<Vec<_>>()
        })
        .collect();
    let (mut best, mut arg) = (-1.0f32, (0u8, false));
    for rot in 0..4u8 {
        for conj in [false, true] {
            let mut sum = 0.0f32;
            for blk in &owned {
                let o = decode_block(blk, t, rot, conj, pm, qm, &mut dec, &mut sl, &mut ls, &mut lp, &mut lq);
                sum += o.agreement;
            }
            if sum > best {
                best = sum;
                arg = (rot, conj);
            }
        }
    }
    arg
}

/// Decode every block of every frame at one coding level. Blocks at a
/// different level stay with `decoded = false` (their agreement is near 0.5).
pub fn decode_frames(frames: &[Frame], level: &str) -> Result<Vec<BlockOut>, TableError> {
    let t = load_level(level)?;
    let (pm, qm) = parity_masks(&t);
    let (rot, conj) = resolve_orientation(frames, &t, &pm, &qm);
    let mut dec = TurboDecoder::new();
    let (mut sl, mut ls, mut lp, mut lq) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut out = Vec::new();
    let bs = if t.fecsy > 0 { t.fecsy } else { 640 };
    for f in frames {
        let d = f.data_symbols();
        let nb = d.len() / bs;
        for b in 0..nb {
            out.push(decode_block(
                &d[b * bs..(b + 1) * bs], &t, rot, conj, &pm, &qm,
                &mut dec, &mut sl, &mut ls, &mut lp, &mut lq,
            ));
        }
    }
    Ok(out)
}

/// All QPSK coding levels this bearer defines (Annex C file names), strongest
/// coding first. `R` is spelled `RE` in the files but named `R` here.
pub const Q_LEVELS: [&str; 9] = ["L8", "L7", "L6", "L5", "L4", "L3", "L2", "L1", "R"];

/// A loaded coding level: its tables and the present-position masks.
pub type Loaded = (LevelTables, Vec<bool>, Vec<bool>);

/// Load the tables for a set of levels once, for reuse across many frames
/// (e.g. a streaming session). Unknown/absent levels are skipped.
pub fn load_candidates(levels: &[&str]) -> Vec<Loaded> {
    load_candidates_variant(levels, "4B")
}

/// Like [`load_candidates`] but for a given block variant ("4B" or "1B").
pub fn load_candidates_variant(levels: &[&str], variant: &str) -> Vec<Loaded> {
    levels
        .iter()
        .filter_map(|l| load_level_variant(l, variant).ok())
        .map(|t| {
            let (pm, qm) = parity_masks(&t);
            (t, pm, qm)
        })
        .collect()
}

/// Decode every block, detecting each block's coding level. Block 0 of a frame
/// takes the frame's UW level; blocks 1-3 are searched over `candidates`
/// (default [`Q_LEVELS`]) and take the first level that passes acceptance, so
/// the ~40 % of blocks coded for stronger terminals are reached too. The
/// forward bearer changes code rate block by block (clause 5.3.3).
pub fn decode_frames_auto(frames: &[Frame], candidates: &[&str]) -> Result<Vec<BlockOut>, TableError> {
    let cand = if candidates.is_empty() { &Q_LEVELS[..] } else { candidates };
    let loaded = load_candidates(cand);
    if loaded.is_empty() {
        return Err(TableError::NotFound("no QPSK level tables".into()));
    }
    // orientation: resolve once on the strongest level (first loaded).
    let (t0, pm0, qm0) = &loaded[0];
    let (rot, conj) = resolve_orientation(frames, t0, pm0, qm0);
    Ok(decode_frames_loaded(frames, &loaded, rot, conj))
}

/// Resolve the constellation orientation from a sample of frames against the
/// first loaded level. Exposed so a streaming session can resolve it once.
pub fn resolve_orientation_for(frames: &[Frame], loaded: &[Loaded]) -> (u8, bool) {
    let (t0, pm0, qm0) = &loaded[0];
    resolve_orientation(frames, t0, pm0, qm0)
}

/// Decode frames with pre-loaded level tables and a known orientation. Block 0
/// of each frame takes its UW level; blocks 1-3 are searched over `loaded`.
pub fn decode_frames_loaded(
    frames: &[Frame],
    loaded: &[Loaded],
    rot: u8,
    conj: bool,
) -> Vec<BlockOut> {
    let mut dec = TurboDecoder::new();
    let (mut sl, mut ls, mut lp, mut lq) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut out = Vec::new();
    // Block size from the tables: 640 for 4B, 2560 for a single 1B block.
    let bs = loaded.first().map(|(t, _, _)| t.fecsy).filter(|&b| b > 0).unwrap_or(640);
    for f in frames {
        let d = f.data_symbols();
        let nb = d.len() / bs;
        for b in 0..nb {
            let sym = &d[b * bs..(b + 1) * bs];
            // block 0: trust the UW level; else search the candidates.
            let fixed = if b == 0 {
                loaded.iter().position(|(t, _, _)| t.level == f.level)
            } else {
                None
            };
            let order: Vec<usize> = match fixed {
                Some(i) => vec![i],
                None => (0..loaded.len()).collect(),
            };
            let mut best: Option<BlockOut> = None;
            for &i in &order {
                let (t, pm, qm) = &loaded[i];
                let o = decode_block(
                    sym, t, rot, conj, pm, qm, &mut dec, &mut sl, &mut ls, &mut lp, &mut lq,
                );
                let take = match &best {
                    None => true,
                    Some(bo) => o.agreement > bo.agreement,
                };
                let accepted = o.decoded;
                if take {
                    best = Some(o);
                }
                if accepted {
                    break; // first level that passes wins
                }
            }
            out.push(best.unwrap());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qpsk_cipm_parses_two_bits_per_symbol() {
        // D=2, DF=6: one symbol, I0 is data pos 0, Q0 is q-parity pos 1
        let t = "X\nChannel Interleaving\nD=2, FECSy=1, DF=6, N=4\n\nSymbol I0 Q0 Pattern\n------\n    0   0  13 .-\nTotal data=2\n";
        let (d, df, fecsy, slots) = parse_cipm_qpsk(t).unwrap();
        assert_eq!((d, df, fecsy), (2, 6, 1));
        // data idx 0 -> kind 0 pos 0; q idx 13 -> kind 2 pos 13-12=1
        assert_eq!(slots, vec![0, (2 << 16) | 1]);
    }
}

#[cfg(test)]
mod roundtrip {
    //! Clean-channel round trip with the real SRCC codec: encode a random
    //! block, map it to QPSK, decode it. Validates that per-level tables and
    //! the demap are self-consistent (and thus that level detection can tell
    //! levels apart). Skipped when the ETSI Annex C tables are not present.
    use super::*;
    use crate::turbo::turbo_encode;

    fn map_symbols(df: &[u8], p: &[u8], q: &[u8], t: &LevelTables) -> Vec<C32> {
        // combined streams concatenated as data|p|q, each length DF.
        let bit = |kind: usize, pos: usize| -> f32 {
            let b = match kind {
                0 => df[pos],
                1 => p[pos],
                _ => q[pos],
            };
            if b == 1 { 1.0 } else { -1.0 } // bit 1 -> +axis (demap convention)
        };
        let mut sym = vec![C32::new(0.0, 0.0); t.fecsy];
        for i in 0..t.slots.len() {
            let (k, pos) = t.slot(i);
            let v = bit(k as usize, pos) / std::f32::consts::SQRT_2;
            let s = i / 2;
            if i % 2 == 0 {
                sym[s].re = v;
            } else {
                sym[s].im = v;
            }
        }
        sym
    }

    fn try_level(level: &str) -> bool {
        let t = match load_level(level) {
            Ok(t) => t,
            Err(_) => {
                eprintln!("round-trip {level}: SKIPPED (tables not found)");
                return false; // no tables in this environment: skip
            }
        };
        let info: Vec<u8> = (0..t.d).map(|i| ((i * 2654435761) >> 13 & 1) as u8).collect();
        let (df, p, q) = turbo_encode(&info, &t.perm);
        let sym = map_symbols(&df, &p, &q, &t);
        let (pm, qm) = parity_masks(&t);
        let mut dec = TurboDecoder::new();
        let (mut sl, mut ls, mut lp, mut lq) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let o = decode_block(&sym, &t, 0, false, &pm, &qm, &mut dec, &mut sl, &mut ls, &mut lp, &mut lq);
        assert!(
            o.agreement > 0.99,
            "{level}: clean block agreement {} (want ~1.0)",
            o.agreement
        );
        assert!(o.decoded, "{level}: clean block not accepted");
        eprintln!("round-trip {level}: OK (agreement {:.3})", o.agreement);
        true
    }

    #[test]
    fn clean_blocks_round_trip_all_levels() {
        let tested: Vec<&str> = Q_LEVELS.iter().copied().filter(|l| try_level(l)).collect();
        eprintln!("round-trip: {} level(s) actually tested: {:?}", tested.len(), tested);
        // If the Annex C tables are present, L2 must be among the tested levels
        // and must pass. If nothing was tested, the tables were not located
        // (point DECSAT_BGAN_ANNEX at the folder that holds both AnnexC1 and
        // AnnexC2) — a vacuous pass otherwise hides a real failure.
        if !tested.is_empty() {
            assert!(tested.contains(&"L2"), "tables present but L2 was not tested");
        }
    }
}
