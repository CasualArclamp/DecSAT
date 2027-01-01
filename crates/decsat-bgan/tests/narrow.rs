// made by CasualArclamp
//! Narrow bearer: transmitter -> impaired IQ -> [`NarrowSession`]. The tests
//! that decode need the ETSI Annex C tables (`DECSAT_BGAN_ANNEX`), else skip.

use decsat_bgan::f80t1q::{DATA_SYMS, F80T1Q, pilot_indices};
use decsat_bgan::f80t1q_fec::{Variant, encode_block, load_level};
use decsat_bgan::frame::{C32, uw_bits};
use decsat_bgan::layers::bctpdu::crc_append;
use decsat_bgan::session_narrow::NarrowSession;
use decsat_bgan::tx::{Rng, rrc};

const SPS: usize = 4;
const FS: f64 = F80T1Q.rs * SPS as f64;

/// A broadcast PDU with one AVPList SDU (two AVPs, the frame number in one)
/// and one StatusAckList SDU of two entries.
fn pdu(n: u16) -> Vec<u8> {
    let b = n.to_be_bytes();
    let mut p = vec![0xC9, 0];
    // follows, long, type 7; 12 octets: ForwardBearerCodeRate x 2, ChannelNo x 3 ...
    p.extend([
        0xC7, 11, 0x91, b[0], b[1], 0x91, 0x20, 0x3e, 0x91, 1, 2, 0x91, 3, 4,
    ]);
    // last, short, type 3, 4 octets
    p.extend([0x1B, 0xF8, 0xE8, 0x08, 0xE8]);
    p[1] = p.len() as u8;
    let c = crc_append(&p);
    p.extend(c);
    p
}

/// `n` frames: the PDU in the first block, random bits in the others, whose
/// levels go round `levels`.
fn frames(v: Variant, levels: &[&str], n: usize, r: &mut Rng) -> Vec<C32> {
    let all: Vec<_> = levels.iter().map(|l| load_level(l, v).unwrap()).collect();
    let corner = C32::new(0.5f32.sqrt(), 0.5f32.sqrt());
    let mut out = Vec::new();
    for f in 0..n {
        let mut data = Vec::new();
        for b in 0..DATA_SYMS / v.block_syms() {
            let t = &all[(f + b) % all.len()];
            let mut bits: Vec<u8> = (0..t.d).map(|_| if b == 0 { 0 } else { r.bit() }).collect();
            if b == 0 {
                for (i, x) in pdu(f as u16).iter().enumerate() {
                    for k in 0..8 {
                        bits[8 * i + k] = x >> (7 - k) & 1;
                    }
                }
            }
            // No octet that could start a PDU (0x18, 0x58, 0xC9): random bytes
            // behind one pass the CRC now and then.
            if b != 0 {
                for o in bits.chunks_mut(8) {
                    (o[0], o[2]) = (0, 1);
                }
            }
            data.extend(encode_block(&bits, t));
        }
        let mut data = data.into_iter();
        let uw = uw_bits(levels[f % levels.len()]);
        let pil: Vec<usize> = pilot_indices().collect();
        out.extend((0..F80T1Q.mos).map(|i| match uw.get(i) {
            Some(0) => corner,
            Some(_) => -corner,
            None if pil.contains(&i) => corner,
            None => data.next().unwrap(),
        }));
    }
    out
}

fn noise(r: &mut Rng, n0: f64) -> C32 {
    let s = (n0 / 2.0).sqrt();
    C32::new((s * r.gauss()) as f32, (s * r.gauss()) as f32)
}

fn to_iq(sym: &[C32], esn0: f64, cfo: f64, inverted: bool, r: &mut Rng) -> Vec<C32> {
    let h = rrc(0.25, SPS, 16);
    let mut x = vec![C32::default(); sym.len() * SPS + h.len()];
    for (i, s) in sym.iter().enumerate() {
        for (k, c) in h.iter().enumerate() {
            x[i * SPS + k] += s * *c;
        }
    }
    let n0 = 10f64.powf(-esn0 / 10.0);
    for (i, v) in x.iter_mut().enumerate() {
        let a = 2.0 * std::f64::consts::PI * (cfo / FS * i as f64).fract();
        *v = *v * C32::from_polar(1.0, a as f32 + 0.7) + noise(r, n0);
        if inverted {
            *v = v.conj();
        }
    }
    x
}

fn have_tables() -> bool {
    let ok = load_level("L8", Variant::B4).is_ok();
    if !ok {
        eprintln!("SKIP: Annex C tables not found (set DECSAT_BGAN_ANNEX)");
    }
    ok
}

fn run(iq: &[C32], s: &mut NarrowSession) {
    for c in iq.chunks(4096) {
        s.push(c);
    }
}

#[test]
fn decodes_and_counts_each_pdu_once() {
    if !have_tables() {
        return;
    }
    let mut r = Rng(0x0BAD_CAFE);
    use Variant::*;
    for (v, levels, esn0, cfo, inv) in [
        (B4, &["L8"][..], 3.0, 80.0, false),
        (B4, &["L2"][..], 9.0, -700.0, false),
        (B4, &["R"][..], 11.0, 0.0, false),
        (B4, &["L8", "L3", "R"][..], 11.0, 2500.0, false),
        (B4, &["L5"][..], 6.0, 400.0, true),
        (B1, &["L8"][..], 3.0, 80.0, false),
        (B1, &["L2"][..], 9.0, 1200.0, false),
    ] {
        if levels.iter().any(|l| load_level(l, v).is_err()) {
            eprintln!("SKIP: no {} tables", v.name());
            continue;
        }
        let n = 84;
        let iq = to_iq(&frames(v, levels, n, &mut r), esn0, cfo, inv, &mut r);
        let mut s = NarrowSession::new(FS);
        let t = std::time::Instant::now();
        run(&iq, &mut s);
        let w = s.view();
        println!(
            "{} {levels:?} {esn0} dB {cfo} Hz inverted {inv}: {} [{:.1} dB, {:+.0} Hz, {:.2} s for {:.1} s]",
            v.name(),
            w.message,
            w.esn0_db,
            w.carrier_hz,
            t.elapsed().as_secs_f32(),
            n as f32 * 0.08
        );
        assert!(w.locked && w.variant.as_deref() == Some(v.name()));
        // all but the start, a retune's gap and the last, unfinished round
        let blocks = (DATA_SYMS / v.block_syms()) as u64;
        assert!(w.frames >= n as u64 - 20, "{} frames", w.frames);
        assert!(w.blocks_ok * 100 >= w.frames * blocks * 97);
        assert!(w.broadcast + 3 >= w.frames && w.broadcast <= w.frames);
        // every PDU is distinct, so each count follows from their number
        assert_eq!(w.broadcast_pdus.len() as u64, w.broadcast);
        assert_eq!(w.status_acks, 2 * w.broadcast);
        assert_eq!(
            w.avp_types,
            vec![("ForwardBearerCodeRate".into(), 4 * w.broadcast)]
        );
    }
}

#[test]
fn lock_is_given_up_and_found_again() {
    if !have_tables() {
        return;
    }
    let mut r = Rng(0x10CC);
    let mut s = NarrowSession::new(FS);
    let a = to_iq(
        &frames(Variant::B4, &["L4"], 40, &mut r),
        8.0,
        50.0,
        false,
        &mut r,
    );
    run(&a, &mut s);
    assert!(s.view().locked && s.view().sync_locked);
    let quiet: Vec<C32> = (0..FS as usize * 6).map(|_| noise(&mut r, 1.0)).collect();
    run(&quiet, &mut s);
    assert!(
        !s.view().locked && !s.view().sync_locked,
        "{}",
        s.view().message
    );
    // another carrier, the spectrum the other way up
    let b = to_iq(
        &frames(Variant::B4, &["L6"], 50, &mut r),
        8.0,
        300.0,
        true,
        &mut r,
    );
    run(&b, &mut s);
    let v = s.view();
    assert!(
        v.locked && v.level.as_deref() == Some("L6"),
        "{}",
        v.message
    );
}

/// No lock on noise, and no growth: it may sit on an empty channel for days.
#[test]
fn noise_does_not_lock_or_pile_up() {
    let mut r = Rng(0xD15C);
    let mut s = NarrowSession::new(FS);
    for _ in 0..30 {
        let iq: Vec<C32> = (0..FS as usize).map(|_| noise(&mut r, 1.0)).collect();
        run(&iq, &mut s);
        let v = s.view();
        assert!(!v.sync_locked && !v.locked && v.blocks_ok == 0);
        assert!(s.held().0 < F80T1Q.mos * 15, "{:?}", s.held());
    }
}
