// made for the narrow Inmarsat forward bearer (F80T1Q-1B / -4B) by Sinager;
// demap, acceptance and level search reworked by CasualArclamp
//! FEC for the narrow F80T1Q bearer: QPSK soft demap, de-interleave, turbo
//! decode and descramble, to the block payload.
//!
//! Reuses the bearer-independent parts of the wide-bearer receiver:
//! [`crate::fec::deinterleave`], [`crate::turbo`] (same SRCC) and
//! [`crate::frame::scramble`] (1+X+X^15, 0x6959). Two things are new: the
//! Annex C.2 file carries two bits per symbol (QPSK) instead of four, and the
//! acceptance test is scaled to these shorter blocks.
//!
//! The Annex C tables are ETSI copyright and not in the repo; they load from
//! the same place as the wide bearer (see [`crate::tables`]).

use crate::f80t1q::{Frame, Q_LEVELS};
use crate::fec::{deinterleave, payload_bytes};
use crate::frame::C32;
use crate::tables::{LevelTables, TableError, locate, parse_tci};
use crate::turbo::{TurboDecoder, turbo_encode};

/// What a block must reach to be taken as right, by level: the share of its
/// parity bits that match when it is encoded again, and the likelihood ratio
/// in nats per channel bit (the wide bearer's two tests, see
/// [`crate::fec::decode_block`]). One pair of lines does not do here. The
/// wide bearer's 1200 nats are more than a 4B block can score (1280 channel
/// bits x ln 2 = 887), and the weaker the code, the nearer some codeword lies
/// to any input: at R, with 164 parity bits, noise reaches an agreement of
/// 0.945. Each line lies between the best wrong and the worst right decode
/// that the test `calibrate` finds; at R the two meet, so there it favours
/// refusing a block at the edge of its range.
pub fn accept_lines(level: &str) -> (f32, f32) {
    match level {
        "L8" => (0.70, -0.09),
        "L7" => (0.71, 0.04),
        "L6" => (0.73, 0.10),
        "L5" => (0.74, 0.19),
        "L4" => (0.77, 0.29),
        "L3" => (0.79, 0.36),
        "L2" => (0.81, 0.42),
        "L1" => (0.84, 0.48),
        _ => (0.90, 0.60),
    }
}
const ESCALE: f32 = 0.75;
const NITER: usize = 10;

/// How a frame is divided into FEC blocks (Table 5.10). ETSI's Annex C
/// archives (V1.1.1) hold tables for 4B only, so 1B is untested: it is tried
/// when `F80T1Q<level>_1B_*.TXT` files are there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Variant {
    /// One block of 2560 symbols.
    B1,
    /// Four blocks of 640 symbols.
    B4,
}

impl Variant {
    pub const ALL: [Variant; 2] = [Variant::B4, Variant::B1];
    /// As the Annex C file names have it.
    pub fn name(self) -> &'static str {
        match self {
            Variant::B1 => "1B",
            Variant::B4 => "4B",
        }
    }
    pub fn block_syms(self) -> usize {
        match self {
            Variant::B1 => 2560,
            Variant::B4 => 640,
        }
    }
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
    let val = |n: &str| header_val(text, n).ok_or_else(|| TableError::Parse(format!("no {n}=")));
    let (d, df, fecsy) = (val("D")?, val("DF")?, val("FECSy")?);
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

/// Load the tables for one coding level (one of [`Q_LEVELS`]) and division.
pub fn load_level(level: &str, variant: Variant) -> Result<LevelTables, TableError> {
    let (c1, c2) = locate()?;
    let fl = if level == "R" { "RE" } else { level };
    let rd = |p: std::path::PathBuf| {
        std::fs::read_to_string(&p)
            .map_err(|e| TableError::NotFound(format!("{}: {e}", p.display())))
    };
    let v = variant.name();
    let perm = parse_tci(&rd(c1.join(format!("F80T1Q{fl}_{v}_TCI.TXT")))?)?;
    let (d, df, fecsy, slots) = parse_cipm_qpsk(&rd(c2.join(format!("F80T1Q{fl}_{v}_CIPM.TXT")))?)?;
    if perm.len() != df || d + 4 != df || fecsy != variant.block_syms() {
        return Err(TableError::Parse(format!(
            "F80T1Q{fl}_{v}: interleaver {}, D {d}, DF {df}, {fecsy} symbols",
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

/// The tables of every level of one division that are there to be read.
pub fn load_all(variant: Variant) -> Vec<LevelTables> {
    Q_LEVELS
        .iter()
        .filter_map(|l| load_level(l, variant).ok())
        .collect()
}

/// One decoded block.
#[derive(Debug, Clone)]
pub struct BlockOut {
    pub level: &'static str,
    /// Share of the parity bits that match when encoded again (0.5 = chance).
    pub agreement: f32,
    /// Likelihood-ratio score, nats per channel bit.
    pub lr: f32,
    /// Passed both tests, see [`accept_lines`].
    pub decoded: bool,
    /// Descrambled payload, D bits packed MSB first (D/8 bytes).
    pub payload: Vec<u8>,
}

/// The turbo decoder and its working memory.
#[derive(Default)]
pub struct Fec {
    dec: TurboDecoder,
    llr: Vec<f32>,
    ls: Vec<f32>,
    lp: Vec<f32>,
    lq: Vec<f32>,
    bits: Vec<u8>,
    post: Vec<f32>,
}

impl Fec {
    /// Decode one block of `t.fecsy` symbols in the constellation of Figure
    /// 5.7, where the first bit of a symbol is the sign of I and the second
    /// that of Q, 0 positive (Table 5.6). `None` when `sym` is not a block
    /// of this table's length.
    pub fn block(&mut self, sym: &[C32], t: &LevelTables) -> Option<BlockOut> {
        if sym.len() != t.fecsy {
            return None;
        }
        // ln P(0)/P(1) of a QPSK axis at unit power: 2 sqrt(2) y / N0. The
        // noise is taken as the wide bearer's calibrated N0; max-log-MAP
        // does not mind the scale.
        let pwr = sym.iter().map(|s| s.norm_sqr()).sum::<f32>() / sym.len() as f32;
        let k = 2.0 * std::f32::consts::SQRT_2 / crate::fec::N0 / pwr.max(1e-12).sqrt();
        self.llr.clear();
        self.llr
            .extend(sym.iter().flat_map(|s| [k * s.re, k * s.im]));
        deinterleave(&self.llr, t, &mut self.ls, &mut self.lp, &mut self.lq);
        self.dec.decode(
            &self.ls,
            &self.lp,
            &self.lq,
            &t.perm,
            NITER,
            ESCALE,
            &mut self.bits,
            &mut self.post,
        );
        // Encode it again and compare with what came in, as
        // `fec::decode_block` does: there is no CRC at this layer.
        let info = &self.bits[..t.d];
        let (df, p, q) = turbo_encode(info, &t.perm);
        let streams = [&df, &p, &q];
        let (mut par, mut same, mut ll) = (0usize, 0usize, 0.0f64);
        for (i, &l) in self.llr.iter().enumerate() {
            let (kind, pos) = t.slot(i);
            let agree = streams[kind as usize][pos] == u8::from(l < 0.0);
            if kind != 0 {
                par += 1;
                same += usize::from(agree);
            }
            let p_err = 1.0 / (1.0 + (l.abs() as f64).min(27.0).exp());
            ll += if agree { (-p_err).ln_1p() } else { p_err.ln() } + std::f64::consts::LN_2;
        }
        let agreement = same as f32 / par.max(1) as f32;
        let lr = (ll / self.llr.len() as f64) as f32;
        let (least_ag, least_lr) = accept_lines(&t.level);
        Some(BlockOut {
            level: Q_LEVELS.iter().find(|l| **l == t.level).copied()?,
            agreement,
            lr,
            decoded: df == self.bits && agreement > least_ag && lr > least_lr,
            payload: payload_bytes(info),
        })
    }

    /// Decode every block of a frame. The first takes the UW's level (clause
    /// 5.3.4.0); each later one is tried at that level, then at the others,
    /// and takes the first that passes. A block nothing fits comes back with
    /// its best try, `decoded` false.
    pub fn frame(&mut self, f: &Frame, tables: &[LevelTables], inverted: bool) -> Vec<BlockOut> {
        let Some(n) = tables.first().map(|t| t.fecsy) else {
            return Vec::new();
        };
        let uw = tables.iter().filter(|t| t.level == f.level);
        let rest = tables.iter().filter(|t| t.level != f.level);
        let order: Vec<&LevelTables> = uw.chain(rest).collect();
        let data = f.data_symbols(inverted);
        data.chunks_exact(n)
            .enumerate()
            .filter_map(|(b, sym)| {
                let tries = if b == 0 && order[0].level == f.level {
                    1
                } else {
                    order.len()
                };
                let mut best: Option<BlockOut> = None;
                for t in &order[..tries] {
                    let Some(o) = self.block(sym, t) else {
                        continue;
                    };
                    let done = o.decoded;
                    if done || best.as_ref().is_none_or(|b| o.lr > b.lr) {
                        best = Some(o);
                    }
                    if done {
                        break;
                    }
                }
                best
            })
            .collect()
    }
}

/// A block of a frame as transmitted, for the tests: scramble, encode,
/// puncture and map. Never keys a radio.
pub fn encode_block(bits: &[u8], t: &LevelTables) -> Vec<C32> {
    let (df, p, q) = turbo_encode(&crate::frame::scramble(bits), &t.perm);
    let streams = [&df, &p, &q];
    let axis = |i: usize| {
        let (kind, pos) = t.slot(i);
        let a = std::f32::consts::FRAC_1_SQRT_2;
        if streams[kind as usize][pos] == 0 {
            a
        } else {
            -a
        }
    };
    (0..t.fecsy)
        .map(|s| C32::new(axis(2 * s), axis(2 * s + 1)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tx::Rng;

    #[test]
    fn qpsk_cipm_parses_two_bits_per_symbol() {
        // D=2, DF=6: one symbol, I0 is data pos 0, Q0 is q-parity pos 1
        let t = "X\nChannel Interleaving\nD=2, FECSy=1, DF=6, N=4\n\nSymbol I0 Q0 Pattern\n------\n    0   0  13 .-\nTotal data=2\n";
        let (d, df, fecsy, slots) = parse_cipm_qpsk(t).unwrap();
        assert_eq!((d, df, fecsy), (2, 6, 1));
        // data idx 0 -> kind 0 pos 0; q idx 13 -> kind 2 pos 13-12=1
        assert_eq!(slots, vec![0, (2 << 16) | 1]);
    }

    fn have_tables() -> bool {
        let ok = load_level("L8", Variant::B4).is_ok();
        if !ok {
            eprintln!("SKIP: Annex C tables not found (set DECSAT_BGAN_ANNEX)");
        }
        ok
    }

    fn noisy(s: &[C32], esn0: f32, r: &mut Rng) -> Vec<C32> {
        let sd = (10f32.powf(-esn0 / 10.0) / 2.0).sqrt();
        s.iter()
            .map(|v| v + C32::new(r.gauss() as f32, r.gauss() as f32) * sd)
            .collect()
    }

    /// Every level of both divisions, bit for bit, in noise.
    #[test]
    fn every_level_decodes() {
        if !have_tables() {
            return;
        }
        let mut r = Rng(0xB10C);
        let mut fec = Fec::default();
        for v in Variant::ALL {
            let all = load_all(v);
            // the published archive has no 1B tables
            assert!(all.len() == Q_LEVELS.len() || v == Variant::B1);
            for t in &all {
                // 4 dB above the Shannon limit at this many bits a symbol
                let rate = t.d as f32 / t.fecsy as f32;
                let esn0 = 10.0 * (2f32.powf(rate) - 1.0).log10() + 4.0;
                for _ in 0..3 {
                    let bits: Vec<u8> = (0..t.d).map(|_| r.bit()).collect();
                    let o = fec.block(&noisy(&encode_block(&bits, t), esn0, &mut r), t);
                    let o = o.unwrap();
                    let name = format!("{} {} at {esn0:.1} dB", t.level, v.name());
                    assert!(o.decoded, "{name}: {} {}", o.agreement, o.lr);
                    let want = payload_bytes(&crate::frame::scramble(&bits));
                    assert_eq!(o.payload, want, "{name}");
                }
            }
        }
    }

    /// The figures behind the two acceptance lines: the best that noise and
    /// blocks of another level reach, and the worst a right decode gives.
    /// `cargo test --release -p decsat-bgan calibrate -- --ignored --nocapture`
    #[test]
    #[ignore = "a long run: prints the acceptance test's margins"]
    fn calibrate() {
        use rayon::prelude::*;
        let all = Variant::ALL.map(load_all);
        let jobs: Vec<(usize, usize)> = (0..2)
            .flat_map(|v| (0..all[v].len()).map(move |k| (v, k)))
            .collect();
        let lines: Vec<String> = jobs
            .par_iter()
            .map(|&(vi, k)| {
                let (v, all) = (Variant::ALL[vi], &all[vi]);
                let t = &all[k];
                let mut r = Rng(0x5EED_CA11 + (vi * 16 + k) as u64 * 7919);
                let mut fec = Fec::default();
                let n = if v == Variant::B4 { 4000 } else { 1000 };
                let (mut ag, mut lr, mut false_ok) = (0f32, f32::MIN, 0);
                for i in 0..n {
                    let sym = if i % 2 == 0 {
                        noisy(&vec![C32::default(); t.fecsy], 0.0, &mut r)
                    } else {
                        let o = &all[(k + 1 + i / 2 % (all.len() - 1)) % all.len()];
                        let bits: Vec<u8> = (0..o.d).map(|_| r.bit()).collect();
                        noisy(&encode_block(&bits, o), (i % 13) as f32, &mut r)
                    };
                    let o = fec.block(&sym, t).unwrap();
                    (ag, lr) = (ag.max(o.agreement), lr.max(o.lr));
                    false_ok += usize::from(o.decoded);
                }
                let (mut gag, mut glr, mut right, mut kept) = (1f32, f32::MAX, 0, 0);
                for i in 0..n / 2 {
                    let bits: Vec<u8> = (0..t.d).map(|_| r.bit()).collect();
                    let esn0 = -2.0 + (i % 56) as f32 * 0.25;
                    let o = fec.block(&noisy(&encode_block(&bits, t), esn0, &mut r), t);
                    let o = o.unwrap();
                    if o.payload == payload_bytes(&crate::frame::scramble(&bits)) {
                        right += 1;
                        kept += usize::from(o.decoded);
                        (gag, glr) = (gag.min(o.agreement), glr.min(o.lr));
                    }
                }
                format!(
                    "{} {:2}: wrong: agreement <= {ag:.3}, lr <= {lr:.3}, accepted {false_ok}/{n} | right: agreement >= {gag:.3}, lr >= {glr:.3}, kept {kept}/{right}",
                    v.name(), t.level
                )
            })
            .collect();
        println!("{}", lines.join("\n"));
    }
}
