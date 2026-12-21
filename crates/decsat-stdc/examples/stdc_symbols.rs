//! Decode a file of Inmarsat-C symbols and show each frame row by row.
//!
//! ```text
//! cargo run --release -p decsat-stdc --example stdc_symbols -- SYMBOLS.bin [--rows]
//! ```
//!
//! `SYMBOLS.bin` is one byte a symbol, 0 or 1, at 1200 Bd: what
//! `decsat decode … --decoder psk --modulation bpsk --symbol-rate 1200
//! --out DIR` writes. With `--rows`, each frame's 64 rows are shown: the
//! row's start (shift), whether it came inverted (`~`), and its data
//! symbols that disagree with the decoded bits encoded again.

use decsat_stdc::frame::{Deframer, ROWS};

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("a symbol file");
    let rows = args.any(|a| a == "--rows");
    let raw = std::fs::read(&path).expect("reading the symbol file");
    let sym: Vec<f32> = raw
        .iter()
        .map(|&b| if b & 1 == 0 { 1.0 } else { -1.0 })
        .collect();
    let mut d = Deframer::new();
    let mut frames = Vec::new();
    d.push(&sym, &mut frames);
    d.push(&[0.0; 16], &mut frames);
    for f in &frames {
        println!(
            "frame {:>5} at symbol {:7}: unique word {:2} wrong, {} jumps between rows, {} inside, {} shifts, channel BER {:.2} %, first byte {:02X}",
            f.number().map_or("?".into(), |n| n.to_string()),
            f.start,
            f.sync.uw_errors,
            f.sync.flips,
            f.partial_rows,
            f.sync.shifts,
            100.0 * f.channel_ber(),
            f.bytes[0]
        );
        if rows {
            for r in 0..ROWS {
                println!(
                    "    row {r:2}: shift {:+} {} errors {:3}",
                    f.sync.shift[r],
                    if f.sync.inverted[r] { '~' } else { ' ' },
                    f.row_errors[r]
                );
            }
        }
    }
    println!("{} frames, {} missed", frames.len(), d.missed);
    if let Some(m) = &d.last_miss {
        println!("last miss: {m:?}");
    }
}
