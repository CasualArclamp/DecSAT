// made by CasualArclamp
//! Reads Eutelsat 172B's recorded transfer frames (the GUI's Record button:
//! a .bin of 596-byte frames) for attitude and orbit words, and prints them
//! every `step` cycles of 28 pages, and at the end. Frames that fail their
//! CRC are passed over; bytes lost from the file are searched past.
//!
//!   cargo run --release -p decsat-engine --example beacon_172b -- FILE.bin [step]

use decsat_engine::beacon::aocs::{AocsRx, FRAME_BYTES, PAGES};
use decsat_modem::ccsds::crc16;

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("a .bin of 596-byte frames");
    let step: usize = args.next().and_then(|s| s.parse().ok()).unwrap_or(8);
    let data = std::fs::read(&path).expect("read");
    let good = |at: usize| {
        data.get(at..at + FRAME_BYTES).is_some_and(|f| {
            let (body, crc) = f.split_at(FRAME_BYTES - 2);
            crc16(body).to_be_bytes() == crc
        })
    };
    let mut rx = AocsRx::new();
    let (mut at, mut n, mut bad) = (0, 0usize, 0usize);
    let print = |rx: &AocsRx, n: usize| match rx.view() {
        Some(v) => {
            println!("frame {n}:");
            for (label, text) in v.lines() {
                println!("  {label}: {text}");
            }
        }
        None => println!("frame {n}: no attitude and orbit words"),
    };
    while at + FRAME_BYTES <= data.len() {
        if !good(at) {
            // A frame with errors has a good one after it; otherwise the
            // next good one starts part way along.
            bad += 1;
            at = (at + FRAME_BYTES..=at + FRAME_BYTES)
                .chain(at + 1..at + FRAME_BYTES)
                .find(|&a| good(a))
                .unwrap_or(at + FRAME_BYTES);
            continue;
        }
        rx.push(&data[at..at + FRAME_BYTES]);
        at += FRAME_BYTES;
        n += 1;
        if n.is_multiple_of(usize::from(PAGES) * step.max(1)) {
            print(&rx, n);
        }
    }
    println!("{n} good frames, {bad} bad; at the end:");
    print(&rx, n);
}
