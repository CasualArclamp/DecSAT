// made by CasualArclamp
//! Replay one-byte-per-symbol QPSK captures without a demodulator or SDR.
//! cargo run -p decsat-modem --example edmac2_symbols -- SYMBOLS OUT_DIR
//! Outputs bits as 0/1 bytes; fec.bin packs FEC information MSB first.

use decsat_core::{Iq, Modulation};
use decsat_modem::{
    payload::{PayloadOut, PayloadRx},
    tpc2964::{self, TpcRx},
};
use std::{
    error::Error,
    fs::File,
    io::{BufWriter, Write},
    path::PathBuf,
};

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() != 2 {
        return Err("usage: edmac2_symbols SYMBOLS OUT_DIR".into());
    }
    let symbols = std::fs::read(&args[0])?;
    if symbols.iter().any(|&s| s > 3) {
        return Err("expected one QPSK symbol label (0..3) per byte".into());
    }
    let mut histogram = [0usize; 4];
    for &s in &symbols {
        histogram[s as usize] += 1;
    }
    println!("symbols: {}, histogram: {histogram:?}", symbols.len());
    let points = [
        Iq::new(1.0, 1.0),
        Iq::new(-1.0, 1.0),
        Iq::new(-1.0, -1.0),
        Iq::new(1.0, -1.0),
    ];
    let mut mapping = None;
    'find: for a in 0..4 {
        for b in 0..4 {
            for c in 0..4 {
                for d in 0..4 {
                    let p = [a, b, c, d];
                    if (0..4).any(|i| (i + 1..4).any(|j| p[i] == p[j])) {
                        continue;
                    }
                    let trial: Vec<_> = symbols
                        .iter()
                        .take(60_000)
                        .map(|&s| points[p[s as usize]])
                        .collect();
                    let mut probe = TpcRx::new(Modulation::Qpsk);
                    let mut decoded = Vec::new();
                    for chunk in trial.chunks(4096) {
                        probe.push(chunk, &mut decoded);
                    }
                    if probe.stats.decoded > 0 {
                        mapping = Some(p);
                        break 'find;
                    }
                }
            }
        }
    }
    let mapping =
        mapping.ok_or("no TPC unique words found under the 24 symbol label permutations")?;
    println!("symbol mapping to quadrants: {mapping:?}");
    let dir = PathBuf::from(&args[1]);
    std::fs::create_dir_all(&dir)?;
    let mut fec = BufWriter::new(File::create(dir.join("fec.bin"))?);
    let mut raw_user = BufWriter::new(File::create(dir.join("user.bits"))?);
    let mut inner = BufWriter::new(File::create(dir.join("inner.bits"))?);
    let mut rx = TpcRx::new(Modulation::Qpsk);
    let mut payload = PayloadRx::new(tpc2964::DATA);
    let mut out = PayloadOut::default();
    let mut pending = Vec::new();
    // Start with exactly the 2964 UW search window so the first push does
    // not discard the beginning of an offline recording as live backlog.
    let first = symbols
        .len()
        .min((4 * tpc2964::FRAME + tpc2964::UW_LEN).div_ceil(2));
    for chunk in std::iter::once(&symbols[..first]).chain(symbols[first..].chunks(32_768)) {
        let iq: Vec<_> = chunk.iter().map(|&s| points[mapping[s as usize]]).collect();
        let mut frames = Vec::new();
        rx.push(&iq, &mut frames);
        for (i, frame) in frames.iter().enumerate() {
            pending.extend_from_slice(frame);
            let whole = pending.len() / 8 * 8;
            let packed: Vec<u8> = pending[..whole]
                .as_chunks::<8>()
                .0
                .iter()
                .map(|b| b.iter().fold(0, |a, b| (a << 1) | b))
                .collect();
            fec.write_all(&packed)?;
            pending.drain(..whole);
            out.clear();
            payload.push_frame(
                frame,
                rx.converged().get(i).copied().unwrap_or(false),
                &mut out,
            );
            raw_user.write_all(&out.user_bits)?;
            inner.write_all(&out.inner)?;
        }
    }
    fec.flush()?;
    raw_user.flush()?;
    inner.flush()?;
    println!("TPC: {:?}", rx.stats);
    println!("payload: {:?}", payload.stats);
    Ok(())
}
