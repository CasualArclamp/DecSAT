// made for the narrow Inmarsat forward bearer (F80T1Q4B)
//! Lock a baseband cf32 recording of the narrow F80T1Q bearer and dump the
//! framed symbols. Mirrors the Python reference `decode_f80t1.py`.
//!
//! Usage:
//!   cargo run --release --example f80t1_symbols -- <file.cf32> <fs_hz> [out_dir]
//!
//! Input: interleaved complex float32 (I,Q) at baseband, any sample rate.
//! Output: <out_dir>/data_symbols.cf32  (4x640 QPSK data symbols per frame),
//!         plus a one-line summary on stdout.

use decsat_bgan::f80t1q;
use num_complex::Complex32;
use std::io::Write;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 3 {
        eprintln!("usage: f80t1_symbols <file.cf32> <fs_hz> [out_dir]");
        std::process::exit(2);
    }
    let path = &a[1];
    let fs: f64 = a[2].parse().expect("fs_hz");
    let out = a.get(3).cloned().unwrap_or_else(|| "out_f80t1".into());

    let bytes = std::fs::read(path).expect("read cf32");
    let iq: Vec<Complex32> = bytes
        .chunks_exact(8)
        .map(|c| {
            let re = f32::from_le_bytes([c[0], c[1], c[2], c[3]]);
            let im = f32::from_le_bytes([c[4], c[5], c[6], c[7]]);
            Complex32::new(re, im)
        })
        .collect();

    if a.iter().any(|s| s == "--stream") {
        // Drive the streaming receiver as a VFO would, in small chunks.
        let mut sess = decsat_bgan::session_narrow::NarrowSession::new(fs);
        for ch in iq.chunks(4096) {
            sess.push(ch);
        }
        let v = sess.view();
        println!("stream: {}", v.message);
        return;
    }
    let frames = f80t1q::decode_iq(&iq, fs);
    std::fs::create_dir_all(&out).ok();

    let mut data = Vec::new();
    let mut levels = std::collections::BTreeMap::<&str, usize>::new();
    for f in &frames {
        *levels.entry(f.level).or_default() += 1;
        for s in f.data_symbols() {
            data.extend_from_slice(&s.re.to_le_bytes());
            data.extend_from_slice(&s.im.to_le_bytes());
        }
    }
    let p = format!("{out}/data_symbols.cf32");
    std::fs::File::create(&p).unwrap().write_all(&data).unwrap();

    println!(
        "frames={} levels={:?}  wrote {} ({} data symbols)",
        frames.len(),
        levels,
        p,
        data.len() / 8
    );

    // Optional FEC: `--fec <level>` runs demap + turbo + descramble and writes
    // the payload. Needs the ETSI Annex C tables (DECSAT_BGAN_ANNEX or cwd).
    if let Some(i) = a.iter().position(|s| s == "--fec") {
        let level = a.get(i + 1).map(String::as_str).unwrap_or("L8");
        // `--fec auto` detects each block's level; `--fec L8` fixes it.
        let res = if level == "auto" {
            decsat_bgan::f80t1q_fec::decode_frames_auto(&frames, &[])
        } else {
            decsat_bgan::f80t1q_fec::decode_frames(&frames, level)
        };
        match res {
            Ok(blocks) => {
                let dec = blocks.iter().filter(|b| b.decoded).count();
                let idle = blocks
                    .iter()
                    .filter(|b| b.decoded && b.payload.iter().filter(|&&x| x != 0).count() <= 8)
                    .count();
                if level == "auto" {
                    let mut by_lvl = std::collections::BTreeMap::<&str, usize>::new();
                    for b in blocks.iter().filter(|b| b.decoded) {
                        *by_lvl.entry(b.level.as_str()).or_default() += 1;
                    }
                    println!("FEC auto: decoded by level {by_lvl:?}");
                }
                let mut pb = Vec::new();
                for (n, b) in blocks.iter().enumerate() {
                    if b.decoded {
                        pb.extend_from_slice(&[(n >> 2) as u8, ((n >> 10) & 0xff) as u8, (n & 3) as u8]);
                        pb.extend_from_slice(&b.payload);
                    }
                }
                let pp = format!("{out}/payload_{level}.bin");
                std::fs::File::create(&pp).unwrap().write_all(&pb).unwrap();
                println!(
                    "FEC {level}: blocks={} decoded={} (idle={}, other-level={}), wrote {}",
                    blocks.len(),
                    dec,
                    idle,
                    blocks.len() - dec,
                    pp
                );
                // Reassemble into CRC-valid BCtPDUs and read the BulletinBoard.
                let r = decsat_bgan::f80t1q_reasm::reassemble(&blocks);
                let mut pb = Vec::new();
                for p in &r.pdus {
                    pb.extend_from_slice(&(p.bytes.len() as u16).to_le_bytes());
                    pb.extend_from_slice(&p.bytes);
                }
                let rp = format!("{out}/pdus.bin");
                std::fs::File::create(&rp).unwrap().write_all(&pb).unwrap();
                println!(
                    "reassembly: {} CRC-valid BCtPDUs ({} broadcast), {} BulletinBoards parsed, wrote {}",
                    r.pdus.len(),
                    r.broadcast,
                    r.bulletins.len(),
                    rp
                );
                // BulletinBoard field decode is wired via the existing layer,
                // but its bit offset (BCTPDU_HDR_BITS) was measured on the wide
                // bearer; for this bearer the fields are not yet calibrated, so
                // they are shown as experimental, not relied upon.
                if let Some(bb) = r.bulletins.first() {
                    println!("  BulletinBoard field decode (experimental, offset uncalibrated for this bearer):");
                    println!("    e.g. {bb}");
                }
            }
            Err(e) => eprintln!("FEC not run: {e}"),
        }
    }
}
