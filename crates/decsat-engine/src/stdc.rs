//! Inmarsat-C (STD-C) on a VFO: the NCS common channel or an LES TDM,
//! 1200 Bd BPSK in 8.64 s frames. See `docs/DESIGN.md` §3f.
//!
//! The demodulator is [`PskDemod`] at a known rate, after a carrier
//! estimate of its own: the squared signal has a line at twice the
//! carrier's offset, found by FFT over the first [`ACQUIRE_SECONDS`]. The
//! VFO's baseband is moved onto the carrier before the matched filter, so
//! an offset of a kHz (a common tuning error at L band) costs nothing. The
//! carrier loop is narrowed to [`CARRIER_BN_T`], which slipped less on the
//! recordings than the generic decoder's. The soft symbols go to
//! [`decsat_stdc::Deframer`], which puts each row's polarity right, so a
//! slip that does happen costs at most part of a row.
//!
//! If no frame is found for [`REACQUIRE_FRAMES`] frames, the carrier is
//! estimated again.

use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};

use decsat_core::{Iq, Modulation};
use decsat_stdc::frame::{FRAME_SYMBOLS, Frame};
use decsat_stdc::{Deframer, SYMBOL_RATE};
use num_complex::Complex32;
use rustfft::FftPlanner;

use crate::psk::PskDemod;

/// The least VFO sample rate that works: 2.5 samples a symbol.
pub const LEAST_RATE: f64 = 3000.0;
/// Signal gathered for the carrier estimate.
pub const ACQUIRE_SECONDS: f64 = 2.0;
/// The carrier line must stand this far over the median of the squared
/// signal's spectrum, or there is taken to be no carrier.
const LINE_OVER_MEDIAN: f32 = 30.0;
/// Carrier loop noise bandwidth, normalised to the symbol rate (6 Hz).
pub const CARRIER_BN_T: f64 = 0.005;
/// Roll-off of the matched filter.
pub const ROLL_OFF: f64 = 0.35;
/// Frames without a frame before the carrier is estimated again.
pub const REACQUIRE_FRAMES: f64 = 4.0;
/// Lines of the log kept.
const LINES: usize = 300;
/// Symbols kept for the constellation.
const SCATTER: usize = 1200;

/// One line of the log.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct StdcLine {
    /// Seconds of signal since the VFO started.
    pub seconds: f64,
    pub text: String,
}

/// What the UI shows.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct StdcView {
    /// No carrier found yet (or found again).
    pub searching: bool,
    /// A frame decoded within the last two frames' time.
    pub locked: bool,
    /// Carrier offset from the VFO's centre, Hz.
    pub carrier_hz: f64,
    /// Es/N0 from the demodulator's MER, dB.
    pub es_n0_db: f32,
    /// Frames decoded, and frames missed while following.
    pub frames: u64,
    pub missed: u64,
    /// The last frame's number (frames since 00:00 UTC) and time of day.
    pub frame_number: Option<u16>,
    pub time_utc: Option<String>,
    /// The last frame: unique-word symbols wrong, changes of polarity, and
    /// the channel's symbol error rate as the code saw it.
    pub uw_errors: u32,
    pub flips: u32,
    pub channel_ber: f64,
    /// Phase jumps (between and inside rows) in all frames so far.
    pub flips_total: u64,
    /// Times the carrier was estimated.
    pub acquisitions: u64,
    pub lines: Vec<StdcLine>,
    /// The constellation: recent symbols after the carrier loop.
    #[serde(skip)]
    pub scatter: Vec<Iq>,
    pub message: String,
    /// The VFO is too narrow for the carrier.
    pub too_narrow: bool,
    /// Frames being written (on Record): the file and the frames in it.
    pub recording: Option<(PathBuf, u64)>,
}

pub struct StdcSession {
    in_rate: f64,
    /// Baseband gathered for the carrier estimate.
    acquire: Vec<Iq>,
    /// The carrier's offset, once estimated, and the mixer's phase.
    coarse_hz: Option<f64>,
    nco: f64,
    demod: Option<PskDemod>,
    deframer: Deframer,
    mixed: Vec<Iq>,
    syms: Vec<(u8, Iq)>,
    soft: Vec<f32>,
    frames: Vec<Frame>,
    /// Frames decoded and not yet taken by [`StdcSession::take_frames`].
    pending: Vec<Frame>,
    /// Input samples since the VFO started, and when the last frame came.
    samples: u64,
    last_frame_at: Option<u64>,
    /// The last frame's number and where it started.
    last_number: Option<(u16, u64)>,
    since_acquire: u64,
    view: StdcView,
    lines: VecDeque<StdcLine>,
    scatter: VecDeque<Iq>,
    /// On Record: the decoded frames, 640 bytes each as SatDump's `.frm`.
    file: Option<(std::fs::File, PathBuf, u64)>,
}

impl StdcSession {
    pub fn new(in_rate: f64) -> Self {
        StdcSession {
            in_rate,
            acquire: Vec::new(),
            coarse_hz: None,
            nco: 0.0,
            demod: None,
            deframer: Deframer::new(),
            mixed: Vec::new(),
            syms: Vec::new(),
            soft: Vec::new(),
            frames: Vec::new(),
            pending: Vec::new(),
            samples: 0,
            last_frame_at: None,
            last_number: None,
            since_acquire: 0,
            view: StdcView {
                searching: true,
                too_narrow: in_rate < LEAST_RATE,
                ..Default::default()
            },
            lines: VecDeque::new(),
            scatter: VecDeque::with_capacity(SCATTER),
            file: None,
        }
    }

    /// Write the decoded frames to `dir` while `on`: a file
    /// `{tag}_stdc_{unix time}.frm`, 640 bytes a frame (SatDump's layout).
    pub fn set_recording(&mut self, on: bool, dir: &Path, tag: &str) {
        match (on, self.file.is_some()) {
            (true, false) => {
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                let path = dir.join(format!("{tag}_stdc_{stamp}.frm"));
                let _ = std::fs::create_dir_all(dir);
                if let Ok(f) = std::fs::File::create(&path) {
                    self.file = Some((f, path, 0));
                }
            }
            (false, true) => self.file = None,
            _ => {}
        }
    }

    fn seconds(&self) -> f64 {
        self.samples as f64 / self.in_rate
    }

    fn log(&mut self, text: String) {
        if self.lines.len() == LINES {
            self.lines.pop_front();
        }
        let seconds = self.seconds();
        self.lines.push_back(StdcLine { seconds, text });
    }

    /// Feed the VFO's baseband.
    pub fn push(&mut self, iq: &[Iq]) {
        if self.view.too_narrow {
            return;
        }
        self.samples += iq.len() as u64;
        if self.coarse_hz.is_none() {
            self.acquire.extend_from_slice(iq);
            if (self.acquire.len() as f64) < ACQUIRE_SECONDS * self.in_rate {
                return;
            }
            let gathered = std::mem::take(&mut self.acquire);
            if self.estimate_carrier(&gathered) {
                // The signal gathered is demodulated too: it may hold most
                // of a frame.
                self.demodulate(&gathered);
            }
            return;
        }
        self.demodulate(iq);
    }

    fn demodulate(&mut self, iq: &[Iq]) {
        let Some(f0) = self.coarse_hz else { return };
        // Onto the carrier.
        let step = -std::f64::consts::TAU * f0 / self.in_rate;
        self.mixed.clear();
        for &x in iq {
            let (s, c) = self.nco.sin_cos();
            self.mixed.push(x * Complex32::new(c as f32, s as f32));
            self.nco = (self.nco + step).rem_euclid(std::f64::consts::TAU);
        }
        let demod = self.demod.as_mut().expect("demodulator after the estimate");
        self.syms.clear();
        demod.process(&self.mixed, &mut self.syms);
        self.soft.clear();
        self.soft.extend(self.syms.iter().map(|&(_, y)| y.re));
        for &(_, y) in &self.syms {
            if self.scatter.len() == SCATTER {
                self.scatter.pop_front();
            }
            self.scatter.push_back(y);
        }
        self.frames.clear();
        let missed = self.deframer.missed;
        self.deframer.push(&self.soft, &mut self.frames);
        if self.deframer.missed > missed
            && let Some(m) = self.deframer.last_miss.clone()
        {
            self.view.missed = self.deframer.missed;
            self.log(format!(
                "frame missed at symbol {}: {} rows' unique-word symbols unequal, {} wrong, {} jumps{}",
                m.start,
                m.unequal_rows,
                m.sync.uw_errors,
                m.sync.flips,
                m.channel_ber
                    .map_or(String::new(), |b| format!(", decoded at channel BER {:.1} % and refused", 100.0 * b))
            ));
        }
        let frames = std::mem::take(&mut self.frames);
        for f in &frames {
            self.on_frame(f);
            if let Some((file, _, n)) = &mut self.file
                && file.write_all(&f.bytes).is_ok()
            {
                *n += 1;
            }
        }
        self.pending.extend(frames);

        // No frame for a while: estimate the carrier again.
        self.since_acquire += iq.len() as u64;
        let quiet = self
            .last_frame_at
            .map_or(self.since_acquire, |t| self.samples - t);
        let limit = REACQUIRE_FRAMES * FRAME_SYMBOLS as f64 / SYMBOL_RATE * self.in_rate;
        if quiet as f64 > limit && self.since_acquire as f64 > limit {
            self.log("no frames: looking for the carrier again".into());
            self.coarse_hz = None;
            self.demod = None;
            self.deframer = Deframer::new();
            self.view.searching = true;
        }
    }

    /// The carrier's offset from the line of the squared signal.
    fn estimate_carrier(&mut self, x: &[Iq]) -> bool {
        let n = x.len().next_power_of_two();
        let mut buf: Vec<Complex32> = x.iter().map(|s| s * s).collect();
        buf.resize(n, Complex32::new(0.0, 0.0));
        FftPlanner::new().plan_fft_forward(n).process(&mut buf);
        let mag: Vec<f32> = buf.iter().map(|c| c.norm_sqr()).collect();
        let (k, &peak) = mag
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .expect("a spectrum");
        let mut sorted = mag.clone();
        sorted.sort_by(f32::total_cmp);
        let median = sorted[n / 2].max(1e-30);
        self.view.acquisitions += 1;
        if peak / median < LINE_OVER_MEDIAN {
            self.view.message = "searching: no carrier line".into();
            return false;
        }
        // Parabolic peak, then the bin as a signed frequency, halved.
        let at = |i: isize| mag[i.rem_euclid(n as isize) as usize].sqrt();
        let (a, b, c) = (at(k as isize - 1), at(k as isize), at(k as isize + 1));
        let den = a - 2.0 * b + c;
        let delta = if den.abs() > 1e-12 {
            0.5 * (a - c) / den
        } else {
            0.0
        };
        let bin = k as f64 + f64::from(delta);
        let bin = if bin > n as f64 / 2.0 {
            bin - n as f64
        } else {
            bin
        };
        let f0 = 0.5 * bin * self.in_rate / n as f64;
        self.coarse_hz = Some(f0);
        self.nco = 0.0;
        let mut demod = PskDemod::new(self.in_rate, SYMBOL_RATE, ROLL_OFF, Modulation::Bpsk, 0.0);
        demod.set_carrier_bandwidth(CARRIER_BN_T);
        self.demod = Some(demod);
        self.since_acquire = 0;
        self.view.searching = false;
        self.log(format!(
            "carrier at {f0:+.1} Hz ({:.0} dB over the floor, squared)",
            10.0 * (peak / median).log10()
        ));
        true
    }

    fn on_frame(&mut self, f: &Frame) {
        self.last_frame_at = Some(self.samples);
        // The number from the frame's Bulletin Board, or one on from the
        // last frame's when this one follows it and has none.
        let follows = |(n, at): (u16, u64)| {
            (f.start.abs_diff(at + FRAME_SYMBOLS as u64)
                <= 2 * decsat_stdc::frame::TRACK_SLACK as u64)
                .then(|| ((u32::from(n) + 1) % decsat_stdc::frame::FRAMES_PER_DAY) as u16)
        };
        let number = f.number().or_else(|| self.last_number.and_then(follows));
        self.last_number = number.map(|n| (n, f.start));
        let v = &mut self.view;
        v.frames += 1;
        v.frame_number = number;
        let utc = number.map_or_else(
            || "--:--:--".to_string(),
            |n| {
                let t = Frame::time_of_day(n);
                format!(
                    "{:02}:{:02}:{:05.2}",
                    (t / 3600.0) as u32,
                    ((t % 3600.0) / 60.0) as u32,
                    t % 60.0
                )
            },
        );
        v.time_utc = number.map(|_| utc.clone());
        v.uw_errors = f.sync.uw_errors;
        v.flips = f.sync.flips;
        v.flips_total += u64::from(f.sync.flips + f.partial_rows);
        v.channel_ber = f.channel_ber();
        let text = format!(
            "frame {}{} {utc} UTC · unique word {} wrong · phase jumps: {} between rows, {} inside · symbols lost or gained: {} · channel BER {:.2} % · first byte {:02X}",
            number.map_or("?".into(), |n| n.to_string()),
            if f.number().is_none() && number.is_some() {
                " (counted on)"
            } else {
                ""
            },
            f.sync.uw_errors,
            f.sync.flips,
            f.partial_rows,
            f.sync.shifts,
            100.0 * f.channel_ber(),
            f.bytes[0]
        );
        self.log(text);
    }

    /// The frames decoded since the last call, oldest first.
    pub fn take_frames(&mut self) -> Vec<Frame> {
        std::mem::take(&mut self.pending)
    }

    /// The carrier's offset from the VFO's centre, Hz, once found.
    pub fn carrier_offset_hz(&self) -> Option<f64> {
        let f0 = self.coarse_hz?;
        Some(f0 + self.demod.as_ref().map_or(0.0, |d| d.carrier_offset_hz()))
    }

    pub fn view(&self) -> StdcView {
        let mut v = self.view.clone();
        if let Some(d) = &self.demod {
            v.es_n0_db = d.mer_db();
        }
        v.carrier_hz = self.carrier_offset_hz().unwrap_or(0.0);
        let frame_samples = FRAME_SYMBOLS as f64 / SYMBOL_RATE * self.in_rate;
        v.locked = self
            .last_frame_at
            .is_some_and(|t| ((self.samples - t) as f64) < 2.0 * frame_samples);
        v.lines = self.lines.iter().cloned().collect();
        v.recording = self.file.as_ref().map(|(_, p, n)| (p.clone(), *n));
        v.scatter = self.scatter.iter().copied().collect();
        v.message = if v.too_narrow {
            format!(
                "VFO too narrow: {:.0} S/s of IQ, Inmarsat-C needs {LEAST_RATE:.0} or more (a VFO of 2 kHz or wider)",
                self.in_rate
            )
        } else if v.searching {
            if v.message.is_empty() {
                format!("searching: gathering {ACQUIRE_SECONDS:.0} s for the carrier")
            } else {
                v.message
            }
        } else if v.frames == 0 {
            "carrier found: waiting for a frame (8.64 s each)".into()
        } else {
            format!(
                "{} frames · last {} at {} UTC",
                v.frames,
                v.frame_number.unwrap_or(0),
                v.time_utc.clone().unwrap_or_default()
            )
        };
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use decsat_stdc::frame::{FRAME_BYTES, encode};

    /// `frames` STD-C frames as baseband at `rate`, `offset_hz` off centre,
    /// RRC-shaped, with noise at `es_n0_db`.
    fn signal(frames: &[[u8; FRAME_BYTES]], rate: f64, offset_hz: f64, es_n0_db: f64) -> Vec<Iq> {
        let sps = rate / SYMBOL_RATE;
        let taps = decsat_dsp::rrc::rrc_taps(sps, ROLL_OFF, 8);
        let mut fir = decsat_dsp::fir::Fir::new(taps);
        let syms: Vec<f32> = frames.iter().flat_map(encode).collect();
        let n = (syms.len() as f64 * sps) as usize;
        let mut up = vec![Iq::new(0.0, 0.0); n];
        for (i, &s) in syms.iter().enumerate() {
            up[(i as f64 * sps) as usize] = Iq::new(s * sps.sqrt() as f32, 0.0);
        }
        let mut shaped = Vec::new();
        fir.process(&up, &mut shaped);
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut gauss = move || {
            let mut s = 0.0;
            for _ in 0..12 {
                seed ^= seed >> 12;
                seed ^= seed << 25;
                seed ^= seed >> 27;
                s += (seed.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64;
            }
            (s - 6.0) as f32
        };
        // Es = 1 per symbol spread over sps samples: noise per sample.
        let sigma = ((0.5 / 10f64.powf(es_n0_db / 10.0)) as f32).sqrt();
        shaped
            .iter()
            .enumerate()
            .map(|(i, &x)| {
                let ph = std::f64::consts::TAU * offset_hz * i as f64 / rate + 0.7;
                let rot = Complex32::new(ph.cos() as f32, ph.sin() as f32);
                x * rot + Iq::new(sigma * gauss(), sigma * gauss())
            })
            .collect()
    }

    fn payload(seed: u8) -> [u8; FRAME_BYTES] {
        let mut b = [0u8; FRAME_BYTES];
        for (i, x) in b.iter_mut().enumerate() {
            *x = (i as u8).wrapping_mul(37).wrapping_add(seed);
        }
        // As on air: the encoder ends at zero (the last byte codes as 0).
        b[FRAME_BYTES - 1] = if decsat_stdc::frame::SCRAMBLING[FRAME_BYTES / 4 - 1] == 1 {
            0xFF
        } else {
            0
        };
        b
    }

    #[test]
    fn decodes_a_synthetic_carrier_off_centre() {
        let rate = 9600.0;
        let sent: Vec<_> = (0..5).map(payload).collect();
        let iq = signal(&sent, rate, 730.0, 10.0);
        let mut s = StdcSession::new(rate);
        for piece in iq.chunks(1000) {
            s.push(piece);
        }
        let got = s.take_frames();
        let v = s.view();
        assert!(
            (v.carrier_hz - 730.0).abs() < 5.0,
            "carrier {}",
            v.carrier_hz
        );
        // The first frame starts with the signal, before the estimate is
        // done; the rest must all come out.
        assert!(got.len() >= 4, "{} frames", got.len());
        for f in &got {
            assert!(sent.contains(&f.bytes), "a frame as sent");
        }
    }

    #[test]
    fn too_narrow_says_so() {
        let s = StdcSession::new(2000.0);
        assert!(s.view().too_narrow);
    }

    #[test]
    fn no_carrier_in_noise() {
        let rate = 9600.0;
        let iq = signal(&[], rate, 0.0, 0.0);
        assert!(iq.is_empty());
        let mut seed = 5u64;
        let noise: Vec<Iq> = (0..(3.0 * rate) as usize)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                Iq::new(
                    (seed & 0xFFFF) as f32 / 65536.0 - 0.5,
                    (seed >> 16 & 0xFFFF) as f32 / 65536.0 - 0.5,
                )
            })
            .collect();
        let mut s = StdcSession::new(rate);
        s.push(&noise);
        assert!(s.view().searching);
    }
}
