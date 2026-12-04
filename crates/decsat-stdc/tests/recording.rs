//! The frame layer on a real carrier. Recordings stay out of the
//! repository, so this runs only when `DECSAT_STDC_SYMBOLS` names a file of
//! hard symbols, one byte (0 or 1) each, at 1200 Bd: what
//! `decsat decode … --decoder psk --modulation bpsk --symbol-rate 1200
//! --out DIR` writes as `…-1200Bd-BPSK-….bin`.
//!
//! Checked 2026-12-04 on LES 112 (Burum, 1539.506 MHz) from
//! `gqrx_20261111_184814_1539500000_625000_fc.raw` (`--offset 6000
//! --bandwidth 3000`): 9 frames, numbers 7836–7844, every packet's
//! checksum good, although the demodulator slipped 180° one to three times
//! in most frames.

use decsat_stdc::frame::{Deframer, FRAME_BYTES};

/// The packets of a frame, walked by their headers: (good, bad) checksums.
/// (A stand-in until the packet layer exists.)
fn packets(b: &[u8]) -> (usize, usize) {
    let (mut i, mut good, mut bad) = (0, 0, 0);
    while i < FRAME_BYTES && b[i] != 0 {
        let h = b[i];
        let len = match h >> 6 {
            0 | 1 => usize::from(h & 0x0F) + 1,
            2 if i + 1 < FRAME_BYTES => usize::from(b[i + 1]) + 2,
            3 if i + 2 < FRAME_BYTES => usize::from(u16::from_be_bytes([b[i + 1], b[i + 2]])) + 3,
            _ => break,
        };
        if len < 3 || i + len > FRAME_BYTES {
            bad += 1;
            break;
        }
        let p = &b[i..i + len];
        let (mut c0, mut c1) = (0u8, 0u8);
        for (k, &x) in p.iter().enumerate() {
            let x = if k >= len - 2 { 0 } else { x };
            c0 = c0.wrapping_add(x);
            c1 = c1.wrapping_add(c0);
        }
        let calc = u16::from_be_bytes([c0.wrapping_sub(c1), c1.wrapping_sub(c0.wrapping_mul(2))]);
        let sent = u16::from_be_bytes([p[len - 2], p[len - 1]]);
        if sent == 0 || sent == calc {
            good += 1;
        } else {
            bad += 1;
        }
        i += len;
    }
    (good, bad)
}

#[test]
fn frames_from_a_recording() {
    let Ok(path) = std::env::var("DECSAT_STDC_SYMBOLS") else {
        eprintln!("DECSAT_STDC_SYMBOLS not set: skipped");
        return;
    };
    let raw = std::fs::read(&path).expect("reading the symbol file");
    let sym: Vec<f32> = raw
        .iter()
        .map(|&b| if b & 1 == 0 { 1.0 } else { -1.0 })
        .collect();
    let mut d = Deframer::new();
    let mut frames = Vec::new();
    for piece in sym.chunks(4096) {
        d.push(piece, &mut frames);
    }
    for f in &frames {
        let (good, bad) = packets(&f.bytes);
        eprintln!(
            "frame {:5} at symbol {:6}: UW errors {:2}, flips {}, channel BER {:.4}, packets {good} good {bad} bad, first {:02x}",
            f.number().unwrap_or(0),
            f.start,
            f.sync.uw_errors,
            f.sync.flips,
            f.channel_ber(),
            f.bytes[0]
        );
        assert!(good > 0, "frame {:?} has no good packet", f.number());
        assert_eq!(bad, 0, "frame {:?} has a bad packet", f.number());
    }
    let expected = (sym.len() - 10368) / 10368;
    assert!(
        frames.len() >= expected,
        "{} frames of about {expected}",
        frames.len()
    );
    for w in frames.windows(2) {
        assert_eq!(
            w[1].number().unwrap(),
            w[0].number().unwrap() + 1,
            "frames in sequence"
        );
        assert_eq!(w[1].start - w[0].start, 10368);
    }

    // SatDump's frames of the same carrier, if given (`inmarsat_std_c.frm`,
    // 640 bytes a frame): each one whose packets all check must be one of
    // ours, byte for byte. SatDump keeps frames with a phase slip in them
    // inverted in part (on this recording frame 7844, a bad checksum in its
    // first packet); those are only reported.
    if let Some(frm) = std::env::var("DECSAT_STDC_SATDUMP_FRM")
        .ok()
        .filter(|f| !f.is_empty())
    {
        let theirs = std::fs::read(&frm).expect("reading SatDump's .frm");
        for t in theirs.as_chunks::<FRAME_BYTES>().0 {
            let n = u16::from_be_bytes([t[2], t[3]]);
            let ours = frames.iter().find(|f| f.number() == Some(n));
            let ours = ours.unwrap_or_else(|| panic!("SatDump's frame {n} not found here"));
            if packets(t).1 > 0 {
                eprintln!(
                    "frame {n}: SatDump's copy has a bad packet; ours {:?} (good, bad)",
                    packets(&ours.bytes)
                );
                continue;
            }
            assert_eq!(&ours.bytes[..], t, "frame {n} differs from SatDump's");
            eprintln!("frame {n}: the same as SatDump's");
        }
    }
}
