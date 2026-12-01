// made by CasualArclamp
//! Inner payload readings of the long EDMAC frames (EDMAC-2, 3072-bit).
//! Framing is independent of whether a supported descrambler produces
//! flags or packets. Unknown data stay
//! unknown. The measured (9,11) frame sequence is also tried, with the
//! clock running through the overhead positions.

use super::{Descrambler, Hdlc, Running};
use crate::edmac::Mode;

#[derive(Clone)]
struct Reading {
    running: Running,
    inverted: bool,
    label: String,
    mask: Option<Vec<u8>>,
}

impl Reading {
    fn frame(&mut self, bits: &[u8]) -> Vec<u8> {
        let mut bits = bits.to_vec();
        self.running.frame(&mut bits);
        if let Some(mask) = &self.mask {
            for (bit, &s) in bits.iter_mut().zip(mask) {
                *bit ^= s;
            }
        }
        if self.inverted {
            bits.iter_mut().for_each(|b| *b ^= 1);
        }
        bits
    }
}

#[derive(Default)]
pub(super) struct UserRx {
    mode: Option<Mode>,
    held: Vec<Vec<u8>>,
    chosen: Option<Reading>,
    pub found: Option<String>,
}

impl UserRx {
    fn readings(&self, mode: Mode) -> Vec<Reading> {
        let mut readings = Vec::new();
        for inverted in [false, true] {
            let seq = crate::edmac::additive_sequence();
            readings.push(Reading {
                running: Running::new(Descrambler::None, false, 0, mode.data_bits(), &[]),
                inverted,
                mask: Some(
                    mode.data_ranges()
                        .into_iter()
                        .flat_map(|r| seq[r].iter().copied())
                        .collect(),
                ),
                label: format!(
                    "EDMAC additive (9,11)/249h, clock includes overhead{}",
                    if inverted { ", inverted" } else { "" }
                ),
            });
            for diff in [false, true] {
                for kind in Descrambler::all() {
                    for frame_clock in [false, true] {
                        if frame_clock && !matches!(kind, Descrambler::Additive { .. }) {
                            continue;
                        }
                        let mut running = Running::new(
                            kind,
                            diff,
                            0,
                            if frame_clock {
                                mode.frame_bits()
                            } else {
                                mode.data_bits()
                            },
                            &[],
                        );
                        if frame_clock {
                            running.seq = mode
                                .data_ranges()
                                .into_iter()
                                .flat_map(|r| running.seq[r].iter().copied())
                                .collect();
                        }
                        readings.push(Reading {
                            running,
                            inverted,
                            mask: None,
                            label: format!(
                                "{}{}{}{}",
                                kind.describe(),
                                if frame_clock {
                                    ", clock includes overhead"
                                } else {
                                    ""
                                },
                                if diff { ", differential" } else { "" },
                                if inverted { ", inverted" } else { "" }
                            ),
                        });
                    }
                }
            }
        }
        readings
    }

    /// Whole payload slots in; decoded bits out once a reading is known.
    /// The first successful probe replays its held frames exactly once.
    /// At most eight frames are retained while probing.
    pub fn push(&mut self, frame: &[u8], mode: Mode, out: &mut Vec<u8>) {
        if self.mode != Some(mode) {
            self.mode = Some(mode);
            self.held.clear();
            self.chosen = None;
            self.found = None;
        }
        if let Some(reading) = &mut self.chosen {
            out.extend(reading.frame(frame));
            return;
        }
        self.held.push(frame.to_vec());
        if self.held.len() > 8 {
            self.held.remove(0);
        }
        if self.held.len() < 4 {
            return;
        }
        let n: usize = self.held.iter().map(Vec::len).sum();
        let mut best = None;
        let mut score = (0, 0);
        for reading in self.readings(mode) {
            let mut probe = reading.clone();
            let mut hdlc = Hdlc::default();
            let mut packets = Vec::new();
            for bits in &self.held {
                hdlc.push(&probe.frame(bits), &mut packets);
            }
            let candidate = (hdlc.good, hdlc.idle_flags);
            // Idle is evidence for HDLC framing, never a valid packet.
            let valid = hdlc.good >= 3
                || (hdlc.idle_flags >= 64 && hdlc.idle_flags * 8 * 10 >= n as u64 * 9);
            if valid && candidate > score {
                score = candidate;
                best = Some(reading);
            }
        }
        if let Some(mut reading) = best {
            self.found = Some(reading.label.clone());
            for bits in self.held.drain(..) {
                out.extend(reading.frame(&bits));
            }
            self.chosen = Some(reading);
        }
    }
}

/// Use supported inner readings to rank otherwise ambiguous modem-frame
/// offsets. Nothing is fitted to the candidate data: every mask and state
/// here is fixed before the recording is read.
pub(super) fn framing_score(mode: Mode, frames: &[u8], inverted: bool) -> u64 {
    if !mode.is_long() {
        return 0;
    }
    let data: Vec<Vec<u8>> = frames
        .chunks_exact(mode.frame_bits())
        .map(|frame| {
            mode.data_ranges()
                .into_iter()
                .flat_map(|r| frame[r].iter().map(|&b| b ^ u8::from(inverted)))
                .collect()
        })
        .collect();
    let n = data.len() * mode.data_bits();
    let mut best = 0;
    let seq = crate::edmac::additive_sequence();
    let mask: Vec<u8> = mode
        .data_ranges()
        .into_iter()
        .flat_map(|r| seq[r].iter().copied())
        .collect();
    for scrambled in [false, true] {
        for flip in [0u8, 1] {
            let mut hdlc = Hdlc::default();
            let mut packets = Vec::new();
            for frame in &data {
                let bits: Vec<u8> = frame
                    .iter()
                    .enumerate()
                    .map(|(i, &b)| b ^ flip ^ if scrambled { mask[i] } else { 0 })
                    .collect();
                hdlc.push(&bits, &mut packets);
            }
            if hdlc.good >= 3 || (hdlc.idle_flags >= 64 && hdlc.idle_flags * 80 >= n as u64 * 9) {
                best = best.max(hdlc.good * 1_000_000 + hdlc.idle_flags * 8);
            }
        }
    }
    best
}
