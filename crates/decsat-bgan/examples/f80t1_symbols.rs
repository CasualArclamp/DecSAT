// made for the narrow Inmarsat forward bearer (F80T1Q-1B / -4B)
//! Run a baseband cf32 recording of a narrow F80T1Q carrier through the
//! receiver and print what it finds. Needs the ETSI Annex C tables
//! (DECSAT_BGAN_ANNEX or the working directory).
//!
//!   cargo run --release -p decsat-bgan --example f80t1_symbols -- FILE.cf32 RATE_HZ [PDUS.bin]
//!
//! PDUS.bin gets the newest distinct broadcast PDUs, each a little-endian u16
//! length and then its bytes, CRC included.

use num_complex::Complex32;
use std::io::{Read, Write};

fn main() -> std::io::Result<()> {
    let a: Vec<String> = std::env::args().collect();
    let Some(fs) = a.get(2).and_then(|v| v.parse::<f64>().ok()) else {
        eprintln!("usage: f80t1_symbols FILE.cf32 RATE_HZ [PDUS.bin]");
        std::process::exit(2);
    };
    let mut file = std::fs::File::open(&a[1])?;
    let mut rx = decsat_bgan::session_narrow::NarrowSession::new(fs);
    let mut buf = Vec::new();
    while Read::by_ref(&mut file)
        .take(1 << 20)
        .read_to_end(&mut buf)?
        > 0
    {
        let iq: Vec<Complex32> = buf
            .as_chunks::<8>()
            .0
            .iter()
            .map(|c| {
                let f = |i: usize| f32::from_le_bytes([c[i], c[i + 1], c[i + 2], c[i + 3]]);
                Complex32::new(f(0), f(4))
            })
            .collect();
        rx.push(&iq);
        buf.clear();
    }
    let v = rx.view();
    println!("{}", v.message);
    println!("Es/N0 {:.1} dB, carrier {:+.0} Hz", v.esn0_db, v.carrier_hz);
    println!("SDUs {:?}\nAVPs {:?}", v.sdu_counts, v.avp_types);
    if let Some(p) = a.get(3) {
        let mut out = std::fs::File::create(p)?;
        for pdu in v.broadcast_pdus.iter() {
            out.write_all(&(pdu.len() as u16).to_le_bytes())?;
            out.write_all(pdu)?;
        }
    }
    Ok(())
}
