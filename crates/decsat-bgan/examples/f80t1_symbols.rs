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
}
