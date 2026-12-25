// made by CasualArclamp
//! Inmarsat Classic Aero on a VFO: DecAero's receiver (same author,
//! GPL-3.0-or-later; its framing after JAERO, see DecAero's NOTICE), run on
//! the VFO's baseband.
//!
//! DecAero's channel worker does all of it on a thread of its own: it names
//! the carrier (P channel at 600, 1200 or 10500 bit/s, R and T bursts, a C
//! voice channel at 8400 or 21000 bit/s), demodulates and decodes it, and
//! sends what it finds as events. This module feeds it the VFO's samples,
//! turns the events into log lines and, on Record, JSON records
//! ([`crate::aero_record`]), plays the voice, and keeps the figures the card
//! shows. Receive only.

use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use decaero_core::su;
use decaero_engine::channel::{self, ChannelStatus, Event, Kind, Request};
use decsat_audio::player::{AudioPlayer, OutputKind};
use decsat_core::Iq;

use crate::aero_record::{Source, event_record};
use crate::ats::{self, Ats, Block, Blocks};

/// Log lines kept for the card.
const LINES: usize = 300;
/// The least baseband rate the receiver locks at (see the VFO's status).
pub const LEAST_RATE: f64 = 9000.0;
/// The voice decoders' sample rate.
const VOICE_RATE: u32 = 8000;

/// One line of what the channel carried.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AeroLine {
    /// Seconds of signal since the VFO started.
    pub seconds: f64,
    pub aes: Option<u32>,
    pub ges: Option<u8>,
    pub title: String,
    pub text: String,
    /// A message (ACARS, user data, a voice assignment), not signalling.
    pub message: bool,
}

/// What the UI shows.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct AeroView {
    /// "P 600", "R/T 1200", "C 8400", "C 21000"; empty while searching.
    pub channel: String,
    pub bit_rate: Option<u32>,
    /// A voice channel.
    pub voice: bool,
    /// A 21000 bit/s call that is not speech (fax or data).
    pub data: bool,
    pub searching: bool,
    pub locked: bool,
    /// Carrier offset from the VFO's centre, Hz (tracked).
    pub carrier_hz: f64,
    pub coherence: f32,
    pub es_n0_db: f32,
    pub eb_n0_db: f32,
    /// Es/N0 above the point where the channel code gives up.
    pub margin_db: f32,
    /// Share of the code's correcting power in use: 0 clean, 1 at the limit.
    pub fec_load: f32,
    pub pre_fec_ber: f32,
    pub clock_ppm: f64,
    pub frames: u64,
    pub uw_wrong: u64,
    pub uw_bits: u64,
    pub crc_good: u64,
    pub crc_bad: u64,
    pub corrected_bits: u64,
    pub lock_losses: u64,
    pub bursts: u64,
    /// Voice frames: voiced, repeated, silent, tone.
    pub voice_frames: [u64; 4],
    pub audio_level: f32,
    /// The aircraft and ground station last named on the channel.
    pub aes: Option<u32>,
    pub ges: Option<u8>,
    pub scatter: Vec<Iq>,
    /// Newest last.
    pub lines: Vec<AeroLine>,
    /// Lines so far, counting those no longer kept.
    pub line_count: u64,
    pub messages: u64,
    pub audio_error: Option<String>,
    /// The file of JSON records while recording, and its size.
    pub recording: Option<(PathBuf, u64)>,
    /// One-line summary for the VFO list.
    pub message: String,
    /// The VFO gives too little IQ for the receiver to lock.
    pub too_narrow: bool,
}

/// The widest VFO, Hz, Identify looks for an Aero carrier in: room for the
/// 21000 bit/s channel (25 kHz) in a VFO drawn loosely round it.
pub const LOOK_MAX_HZ: f64 = 40_000.0;
/// The least signal [`look`] takes, s: the receiver names a carrier from
/// 3 s (its filters keep a little back).
const LOOK_LEAST_S: f64 = 3.2;
/// The least baseband rate [`look`] takes: a 600 bit/s channel's width and a
/// little more. (It is interpolated to [`LEAST_RATE`]; from far below, that
/// would take gigabytes.)
const LOOK_LEAST_RATE: f64 = 2000.0;
/// Times the receiver reads a look. A 600 bit/s frame lasts 2 s, and with
/// the loops' pull-in and the decoder's delay about one 6 s look in twelve
/// ended before a frame came out (on air, 18 channels); the second time the
/// loops have settled.
const LOOK_PASSES: usize = 2;
/// Good checksums, over all the passes, before [`look`] names a carrier:
/// two units, each read twice. A 16-bit CRC passes on other data once in
/// 65 536 units, and a look holds a few hundred at most: two by chance are
/// about one look in 100 000.
const LOOK_GOOD_UNITS: u64 = 2 * LOOK_PASSES as u64;
/// How far from where it looks first a carrier may be, Hz: a neighbour on
/// the slow channels' 5 kHz raster is out of reach.
const LOOK_NEAR_HZ: f64 = 700.0;

/// An Aero carrier that [`look`] found and read.
#[derive(Debug, Clone)]
pub struct Found {
    /// "P 600", "C 8400"… as the decoder's card names it.
    pub channel: String,
    pub bit_rate: u32,
    /// Its centre from the baseband's, Hz.
    pub carrier_hz: f64,
    /// Signal units with a good checksum (one read twice counts twice).
    pub good: u64,
    pub es_n0_db: f32,
    pub coherence: f32,
    pub scatter: Vec<Iq>,
}

impl Found {
    /// Symbols a second: a bit a symbol in A-BPSK (the slow rates), two in
    /// A-QPSK.
    pub fn symbol_rate(&self) -> f64 {
        symbol_rate(self.bit_rate)
    }
}

/// The symbol rate of an Aero bit rate (see [`Found::symbol_rate`]).
pub fn symbol_rate(bit_rate: u32) -> f64 {
    f64::from(bit_rate) / if is_a_bpsk(bit_rate) { 1.0 } else { 2.0 }
}

/// Whether a bit rate is sent as A-BPSK, not A-QPSK.
pub fn is_a_bpsk(bit_rate: u32) -> bool {
    bit_rate <= 1200
}

/// The width of a VFO that decodes a channel of `symbol_rate` (not known:
/// any but the 21000 bit/s one), Hz.
pub fn vfo_width(symbol_rate: Option<f64>) -> f64 {
    match symbol_rate {
        Some(rs) if rs <= 1300.0 => 4000.0,
        Some(rs) if rs > 6000.0 => 25_000.0,
        _ => 12_000.0,
    }
}

/// Is there an Aero carrier in `x`, the baseband of a VFO `width_hz` wide
/// at `rate`? Looked for at the VFO's centre, then near `band_centre_hz`,
/// then over the VFO.
///
/// The test is DecAero's own receiver over the whole look, so what is named
/// here the decoder reads: a line pair in the squared spectrum gives the bit
/// rate, and then signal units must pass their checksums. The line pair
/// alone does not do: 1200 Bd modem carriers beside the Aero channels have
/// it too. Channels of bursts (R and T) are not named: a look seldom has one.
pub fn look(x: &[Iq], rate: f64, width_hz: f64, band_centre_hz: f64) -> Option<Found> {
    if width_hz > LOOK_MAX_HZ || rate < LOOK_LEAST_RATE || (x.len() as f64) < LOOK_LEAST_S * rate {
        return None;
    }
    // The receiver names a slow channel under LEAST_RATE but never locks to
    // it: such a VFO's look is given more samples.
    let (x, rate) = match (LEAST_RATE / rate).ceil() as usize {
        0 | 1 => (x.to_vec(), rate),
        up => (interpolate(x, up), rate * up as f64),
    };
    let x = Arc::new(x);
    let half = width_hz / 2.0;
    let mut tries = vec![(0.0, LOOK_NEAR_HZ)];
    if band_centre_hz.abs() > LOOK_NEAR_HZ / 2.0 {
        tries.push((band_centre_hz, LOOK_NEAR_HZ));
    }
    if half > LOOK_NEAR_HZ {
        tries.push((0.0, half));
    }
    tries
        .into_iter()
        .find_map(|(offset, search)| read_at(&x, rate, width_hz, offset, search))
}

/// The receiver run over `x` for a carrier within `search_hz` of
/// `offset_hz`; what it read, if its checksums say it is Aero.
fn read_at(
    x: &Arc<Vec<Iq>>,
    rate: f64,
    width_hz: f64,
    offset_hz: f64,
    search_hz: f64,
) -> Option<Found> {
    let status = Arc::new(Mutex::new(ChannelStatus::new(1, offset_hz, 0.0)));
    let req = Request {
        id: 1,
        in_rate: rate,
        offset_hz,
        rates: rates_for(width_hz),
        search_hz,
        started_s: 0.0,
        known_rate: None,
        persistent: true,
        eager: false,
    };
    // Rust note: the blocks are queued and the sender dropped, so the
    // worker's loop, run here on this thread, takes them and then ends.
    let (blocks, rx) = mpsc::sync_channel(LOOK_PASSES);
    for _ in 0..LOOK_PASSES {
        blocks.send(x.clone()).ok()?;
    }
    drop(blocks);
    let (events, _unread) = mpsc::channel();
    channel::run(
        req,
        rx,
        status.clone(),
        events,
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicU64::new(0)),
    );
    let s = status.lock().unwrap().clone();
    let bit_rate = match s.kind {
        Kind::P(r) => r,
        Kind::C => {
            if s.wide {
                21_000
            } else {
                8400
            }
        }
        _ => return None,
    };
    (s.crc_good >= LOOK_GOOD_UNITS).then(|| Found {
        channel: s.label(),
        bit_rate,
        carrier_hz: s.carrier_hz,
        good: s.crc_good,
        es_n0_db: s.es_n0_db,
        coherence: s.coherence,
        scatter: s.scatter,
    })
}

/// `x` at `up` times its rate: its spectrum with zeros put outside it.
fn interpolate(x: &[Iq], up: usize) -> Vec<Iq> {
    let n = x.len();
    let mut planner = rustfft::FftPlanner::new();
    let mut spec = x.to_vec();
    planner.plan_fft_forward(n).process(&mut spec);
    let mut out = vec![Iq::new(0.0, 0.0); n * up];
    let pos = n.div_ceil(2);
    out[..pos].copy_from_slice(&spec[..pos]);
    let neg = n - pos;
    let end = out.len();
    out[end - neg..].copy_from_slice(&spec[pos..]);
    planner.plan_fft_inverse(n * up).process(&mut out);
    let g = 1.0 / n as f32;
    out.iter_mut().for_each(|v| *v *= g);
    out
}

struct Worker {
    blocks: SyncSender<Arc<Vec<Iq>>>,
    status: Arc<Mutex<ChannelStatus>>,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        // The worker ends at its next block or within its wait for one; it
        // is not joined, so deleting a VFO never waits on it.
        self.stop.store(true, Ordering::Relaxed);
        drop(self.join.take());
    }
}

pub struct AeroSession {
    in_rate: f64,
    width_hz: f64,
    worker: Option<Worker>,
    events: Receiver<Event>,
    events_tx: mpsc::Sender<Event>,
    samples: u64,
    /// Samples the worker has taken in (it keeps its own count).
    seen: Arc<AtomicU64>,
    /// When (samples) a worker that stopped is started again.
    restart_at: Option<u64>,
    last: ChannelStatus,
    /// The kind of channel the last signal unit or burst came on.
    heard: Option<Kind>,
    /// Air traffic messages of several ACARS blocks, being put together.
    blocks: Blocks,
    lines: VecDeque<AeroLine>,
    line_count: u64,
    messages: u64,
    /// Play calls aloud (the VFO's `voice_auto`).
    voice_on: bool,
    player: Option<AudioPlayer>,
    audio_error: Option<String>,
    log: Option<(std::fs::File, PathBuf, u64)>,
    blocks_dropped: u64,
}

/// The bit rates a VFO `width_hz` wide may hold, likeliest first (DecAero's
/// rule for a decoder placed by hand): a narrow one only a slow carrier, a
/// wide one anything.
fn rates_for(width_hz: f64) -> Vec<u32> {
    if width_hz < 2500.0 {
        vec![600, 1200]
    } else if width_hz > 12_000.0 {
        vec![21_000, 8400, 10_500, 1200, 600]
    } else {
        vec![8400, 10_500, 1200, 600]
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}

impl AeroSession {
    /// A session on baseband at `in_rate`, from a VFO `width_hz` wide.
    pub fn new(in_rate: f64, width_hz: f64) -> Self {
        let (events_tx, events) = mpsc::channel();
        let mut s = Self {
            in_rate,
            width_hz,
            worker: None,
            events,
            events_tx,
            samples: 0,
            seen: Arc::new(AtomicU64::new(0)),
            restart_at: None,
            last: ChannelStatus::new(1, 0.0, 0.0),
            heard: None,
            blocks: Blocks::default(),
            lines: VecDeque::new(),
            line_count: 0,
            messages: 0,
            voice_on: true,
            player: None,
            audio_error: None,
            log: None,
            blocks_dropped: 0,
        };
        s.start();
        s
    }

    fn seconds(&self) -> f64 {
        self.samples as f64 / self.in_rate
    }

    fn start(&mut self) {
        // Rust note: a bounded channel, so a worker that falls behind makes
        // `try_send` fail rather than memory grow.
        let (tx, rx) = mpsc::sync_channel(64);
        let started_s = self.seconds();
        let status = Arc::new(Mutex::new(ChannelStatus::new(1, 0.0, started_s)));
        let stop = Arc::new(AtomicBool::new(false));
        let req = Request {
            id: 1,
            in_rate: self.in_rate,
            offset_hz: 0.0,
            rates: rates_for(self.width_hz),
            search_hz: (self.width_hz * 0.75).max(700.0),
            started_s,
            known_rate: None,
            // The user put the VFO here: it stays on a quiet channel.
            persistent: true,
            eager: false,
        };
        let (st, ev, sp, seen) = (
            status.clone(),
            self.events_tx.clone(),
            stop.clone(),
            self.seen.clone(),
        );
        let join = std::thread::Builder::new()
            .name("aero-channel".into())
            .spawn(move || channel::run(req, rx, st, ev, sp, seen))
            .ok();
        self.worker = join.map(|join| Worker {
            blocks: tx,
            status,
            stop,
            join: Some(join),
        });
        self.restart_at = None;
    }

    /// A block of the VFO's baseband. `lossless` (a file played as fast as
    /// it can be): wait for the worker rather than drop a block it has no
    /// room for.
    pub fn push(&mut self, iq: &[Iq], lossless: bool) {
        self.samples += iq.len() as u64;
        if let Some(w) = &self.worker {
            let block = Arc::new(iq.to_vec());
            let sent = if lossless {
                w.blocks.send(block).is_ok()
            } else {
                w.blocks.try_send(block).is_ok()
            };
            if !sent {
                self.blocks_dropped += 1;
            }
            self.last = w.status.lock().unwrap().clone();
        }
        self.drain();
        // A worker that gave up (nothing found, or the carrier went) is
        // started again after two seconds: the VFO keeps looking.
        if self.last.closed || self.last.kind.stopped() {
            let at = *self
                .restart_at
                .get_or_insert(self.samples + (2.0 * self.in_rate) as u64);
            if self.samples >= at {
                self.worker = None;
                self.start();
            }
        }
    }

    /// Take what the worker has sent.
    fn drain(&mut self) {
        while let Ok(ev) = self.events.try_recv() {
            if let Event::Unit { kind, .. } | Event::Log { kind, .. } = &ev {
                self.heard = Some(*kind);
            }
            if let Event::Voice { pcm, .. } = &ev {
                self.play(pcm);
            }
            let ats = self.air_traffic(&ev);
            if let Some(mut line) = line_of(&ev) {
                if let Some((a, _)) = &ats {
                    line.text = format!("{}\n{}", line.text.trim_end(), a.words);
                }
                self.record(&ev, &line, ats.as_ref());
                self.keep(line);
            }
        }
    }

    /// The CPDLC message or ADS-C request an ACARS message holds, or is the
    /// last block of, and its blocks.
    fn air_traffic(&mut self, ev: &Event) -> Option<(Ats, u32)> {
        let Event::Acars {
            seconds,
            link,
            acars,
            ..
        } = ev
        else {
            return None;
        };
        let (text, blocks) = self.blocks.push(&Block {
            aes: link.aes,
            from_aircraft: link.from_aircraft,
            label: &acars.label,
            id: acars.block_id,
            more: acars.more,
            text: &acars.text,
            seconds: *seconds,
        })?;
        Some((ats::read(&text, link.from_aircraft)?, blocks))
    }

    /// While recording: the event as a JSON record on a line of its own.
    fn record(&mut self, ev: &Event, line: &AeroLine, ats: Option<&(Ats, u32)>) {
        let last = &self.last;
        let named =
            (!matches!(last.kind, Kind::Searching) && !last.kind.stopped()).then_some(last.kind);
        let from = Source {
            // The status is the block's before; the events name theirs.
            kind: self.heard.or(named),
            c_bit_rate: (last.kind == Kind::C).then_some(if last.wide { 21_000 } else { 8400 }),
        };
        let Some((file, _, bytes)) = &mut self.log else {
            return;
        };
        let words = in_a_line(line);
        if let Some(v) = event_record(ev, from, line.aes, line.ges, &words, ats) {
            let text = format!("{v}\n");
            if file.write_all(text.as_bytes()).is_ok() {
                *bytes += text.len() as u64;
            }
        }
    }

    fn keep(&mut self, line: AeroLine) {
        self.line_count += 1;
        self.messages += u64::from(line.message);
        self.lines.push_back(line);
        while self.lines.len() > LINES {
            self.lines.pop_front();
        }
    }

    /// Play the calls, or decode them in silence. Turned off, a call that
    /// is playing stops at once.
    pub fn set_voice(&mut self, on: bool) {
        self.voice_on = on;
        if !on {
            self.player = None;
            self.audio_error = None;
        }
    }

    /// Decoded speech, 8 kHz mono, to the app's player.
    fn play(&mut self, pcm: &[i16]) {
        if !self.voice_on {
            return;
        }
        if self.player.is_none() && self.audio_error.is_none() {
            // A missing audio device is not fatal: the error is shown and
            // decoding carries on without sound.
            match AudioPlayer::start_pcm("Inmarsat Aero voice", OutputKind::Device) {
                Ok(p) => self.player = Some(p),
                Err(e) => self.audio_error = Some(e),
            }
        }
        if let Some(p) = &mut self.player {
            // The player takes interleaved stereo.
            let stereo = pcm
                .iter()
                .flat_map(|&s| {
                    let v = f32::from(s) / 32_768.0;
                    [v, v]
                })
                .collect();
            p.push_pcm(VOICE_RATE, stereo);
        }
    }

    /// Write what the channel carries to `dir` while `on`: a file
    /// `{tag}_aero_{unix time}.jsonl`, a JSON record a line (see
    /// [`event_record`]).
    pub fn set_recording(&mut self, on: bool, dir: &Path, tag: &str) {
        match (on, self.log.is_some()) {
            (true, false) => {
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                let path = dir.join(format!("{tag}_aero_{stamp}.jsonl"));
                let _ = std::fs::create_dir_all(dir);
                if let Ok(f) = std::fs::File::create(&path) {
                    self.log = Some((f, path, 0));
                }
            }
            (false, true) => self.log = None,
            _ => {}
        }
    }

    /// Where the carrier is from the VFO's centre, once locked.
    pub fn carrier_offset_hz(&self) -> Option<f64> {
        self.last.locked.then_some(self.last.carrier_hz)
    }

    pub fn view(&self) -> AeroView {
        let s = &self.last;
        let searching = matches!(s.kind, Kind::Searching | Kind::NotAero | Kind::Ended);
        let bit_rate = match s.kind {
            Kind::P(r) | Kind::Rt(r) => Some(r),
            Kind::C => Some(if s.wide { 21_000 } else { 8400 }),
            _ => None,
        };
        let channel = if searching { String::new() } else { s.label() };
        let who = match (s.aes, s.ges) {
            (Some(a), Some(g)) => format!("  AES {a:06X} GES {g:02X}"),
            (Some(a), None) => format!("  AES {a:06X}"),
            _ => String::new(),
        };
        let message = if searching {
            "Aero: looking for a carrier".to_string()
        } else if !s.locked {
            format!("Aero {channel}: no lock")
        } else if s.kind == Kind::C {
            format!(
                "Aero {channel}: {}{who}",
                if s.data {
                    "fax or data, not decoded"
                } else {
                    "voice"
                }
            )
        } else {
            format!(
                "Aero {channel}: {} good, {} messages{who}",
                s.crc_good, self.messages
            )
        };
        AeroView {
            channel,
            bit_rate,
            voice: s.kind == Kind::C,
            data: s.data,
            searching,
            locked: s.locked,
            carrier_hz: s.carrier_hz,
            coherence: s.coherence,
            es_n0_db: s.es_n0_db,
            eb_n0_db: s.eb_n0_db,
            margin_db: s.margin_db,
            fec_load: s.fec_load,
            pre_fec_ber: s.pre_fec_ber,
            clock_ppm: s.clock_ppm,
            frames: s.frames,
            uw_wrong: s.uw_wrong,
            uw_bits: s.uw_bits,
            crc_good: s.crc_good,
            crc_bad: s.crc_bad,
            corrected_bits: s.corrected_bits,
            lock_losses: s.lock_losses,
            bursts: s.bursts,
            voice_frames: s.voice,
            audio_level: s.audio_level,
            aes: s.aes,
            ges: s.ges,
            scatter: s.scatter.clone(),
            lines: self.lines.iter().cloned().collect(),
            line_count: self.line_count,
            messages: self.messages,
            audio_error: self.audio_error.clone(),
            recording: self.log.as_ref().map(|(_, p, n)| (p.clone(), *n)),
            message,
            too_narrow: false,
        }
    }
}

/// An event in words, for the log; `None` for one that has no line.
fn line_of(ev: &Event) -> Option<AeroLine> {
    let new = |seconds, aes, ges, title, text, message| AeroLine {
        seconds,
        aes,
        ges,
        title,
        text,
        message,
    };
    Some(match ev {
        Event::Unit {
            kind,
            seconds,
            bytes,
            name,
            ..
        } => {
            let meaning = su::p_meaning(bytes);
            let (aes, ges) = match &meaning {
                su::Meaning::Aircraft { aes, ges } => (Some(*aes), Some(*ges)),
                su::Meaning::Assignment(a) => (Some(a.aes), Some(a.ges)),
                _ if *kind == Kind::C && matches!(bytes[0], 0x30 | 0x60) => (
                    Some(
                        (u32::from(bytes[1]) << 16)
                            | (u32::from(bytes[2]) << 8)
                            | u32::from(bytes[3]),
                    ),
                    Some(bytes[4]),
                ),
                _ => (None, None),
            };
            let detail = match meaning {
                su::Meaning::Assignment(a) if *kind != Kind::C => format!(
                    "rx {:.4} MHz  tx {:.4} MHz{}",
                    a.rx_mhz,
                    a.tx_mhz,
                    if a.spot_beam { "  spot beam" } else { "" }
                ),
                su::Meaning::Channel {
                    ges, mhz, bit_rate, ..
                } if *kind != Kind::C => {
                    format!("GES {ges:02X}  {mhz:.4} MHz at {bit_rate} bit/s")
                }
                su::Meaning::Satellite {
                    id,
                    longitude,
                    psmc_mhz,
                } if *kind != Kind::C => format!(
                    "satellite {id} at {longitude:.1}°E  Psmc {:.4} MHz",
                    psmc_mhz[0]
                ),
                _ => match su::call_progress(bytes) {
                    Some(p) => format!("{}\n{}", p.describe(), hex(&bytes[..10])),
                    None => hex(&bytes[..10]),
                },
            };
            // A call announced to an aircraft: what its voice
            // channel will carry.
            let (aes, ges, detail) = match su::announcement(bytes).filter(|_| *kind != Kind::C) {
                Some(a) => (
                    Some(a.aes),
                    Some(a.ges),
                    format!("{}\n{detail}", a.describe()),
                ),
                None => (aes, ges, detail),
            };
            new(*seconds, aes, ges, name.to_string(), detail, false)
        }
        Event::Acars {
            seconds,
            link,
            acars,
            ..
        } => {
            // An aircraft's own text may hold an ADS-C report.
            let down = link
                .from_aircraft
                .then(|| decaero_core::adsc::parse(&acars.text));
            let title = format!(
                "ACARS {} label {} block {}{}",
                acars.registration,
                acars.label,
                acars.block_id,
                if acars.parity_ok {
                    ""
                } else {
                    " (parity error)"
                }
            );
            let mut text = acars.text.clone();
            if let Some(d) = down.filter(|d| !d.groups.is_empty()) {
                text = format!("{}\nADS-C {}", text.trim_end(), d.describe());
            }
            new(*seconds, Some(link.aes), Some(link.ges), title, text, true)
        }
        Event::Data {
            seconds,
            aes,
            ges,
            bytes,
            ..
        } => new(
            *seconds,
            Some(*aes),
            Some(*ges),
            format!("user data, {} octets", bytes.len()),
            hex(bytes),
            true,
        ),
        Event::Assignment {
            seconds,
            assignment: a,
            ..
        } => new(
            *seconds,
            Some(a.aes),
            Some(a.ges),
            "voice channel assigned".into(),
            format!("rx {:.4} MHz  tx {:.4} MHz", a.rx_mhz, a.tx_mhz),
            true,
        ),
        Event::Log {
            seconds,
            aes,
            ges,
            title,
            text,
            ..
        } => new(*seconds, *aes, *ges, title.clone(), text.clone(), false),
        Event::Voice { .. }
        | Event::RawVoice { .. }
        | Event::Found { .. }
        | Event::Closed { .. } => return None,
    })
}

/// What a log line says, without its time and who, on one line.
fn in_a_line(l: &AeroLine) -> String {
    let body: Vec<&str> = l
        .text
        .lines()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .collect();
    if body.is_empty() {
        l.title.clone()
    } else {
        format!("{} · {}", l.title, body.join(" / "))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use decaero_core::pframe::{PEncoder, PFormat};

    /// A P channel at `bit_rate` as on air (offset QPSK of half-sine
    /// pulses, which for A-BPSK is its MSK), `offset_hz` off, at `esn0_db`,
    /// in frames with their checksums (`framed`) or as random bits. Returns
    /// (IQ, rate).
    pub(crate) fn p_signal(
        bit_rate: u32,
        seconds: f64,
        framed: bool,
        offset_hz: f64,
        esn0_db: f32,
    ) -> (Vec<Iq>, f64) {
        let mut seed = 7u32;
        let mut uniform = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1u32 << 24) as f32
        };
        let want = (seconds * f64::from(bit_rate)) as usize;
        let mut enc = PEncoder::new(PFormat::from_rate(bit_rate).unwrap());
        let mut bits: Vec<u8> = Vec::new();
        while bits.len() < want {
            if framed {
                bits.extend(enc.frame(&[]));
            } else {
                bits.push(u8::from(uniform() < 0.5));
            }
        }
        // Started inside a frame, as any look is.
        let bits = &bits[bits.len() - want..];
        let sps = if is_a_bpsk(bit_rate) { 16 } else { 4 };
        let rate = f64::from(bit_rate) * sps as f64;
        let quarter = std::f64::consts::FRAC_PI_2;
        let mut x = vec![Iq::new(0.0, 0.0); (want + 1) * sps];
        if is_a_bpsk(bit_rate) {
            // Each bit turns the phase a quarter circle up or down.
            let mut phase = 0.3f64;
            for (k, v) in x.iter_mut().enumerate().take(want * sps) {
                phase += if bits[k / sps] == 1 {
                    quarter
                } else {
                    -quarter
                } / sps as f64;
                *v = Iq::from_polar(1.0, phase as f32);
            }
        } else {
            for (k, &b) in bits.iter().enumerate() {
                for i in 0..2 * sps {
                    let a = (quarter * (i as f64 + 0.5) / sps as f64).sin() as f32;
                    let a = if b == 1 { a } else { -a };
                    if let Some(v) = x.get_mut(k * sps + i) {
                        *v += if k % 2 == 0 {
                            Iq::new(a, 0.0)
                        } else {
                            Iq::new(0.0, a)
                        };
                    }
                }
            }
        }
        let w = std::f64::consts::TAU * offset_hz / rate;
        let sigma = (sps as f32 / (2.0 * 10f32.powf(esn0_db / 10.0))).sqrt();
        let mut gauss = move || (0..12).map(|_| uniform()).sum::<f32>() - 6.0;
        for (k, v) in x.iter_mut().enumerate() {
            *v = *v * Iq::from_polar(1.0, (w * k as f64) as f32)
                + Iq::new(sigma * gauss(), sigma * gauss());
        }
        (x, rate)
    }

    /// Each P channel is found and read in Identify's 6 s look, off centre
    /// and in noise.
    #[test]
    fn a_look_names_each_p_channel() {
        for bit_rate in [600, 1200, 10_500] {
            let (x, rate) = p_signal(bit_rate, 6.0, true, 180.0, 8.0);
            let f = look(&x, rate, 12_000.0, 0.0).unwrap_or_else(|| panic!("{bit_rate}"));
            assert_eq!(f.bit_rate, bit_rate);
            assert_eq!(f.channel, format!("P {bit_rate}"));
            assert!((f.carrier_hz - 180.0).abs() < 5.0, "{}", f.carrier_hz);
            // A 600 bit/s look holds two frames of six units.
            assert!(f.good >= 12, "{bit_rate}: {}", f.good);
        }
    }

    /// The same modulation and bit rate without Aero's frames has the line
    /// pair but is not named; nor is a look too short or a VFO too wide.
    #[test]
    fn a_look_needs_good_checksums() {
        for bit_rate in [600, 1200, 10_500] {
            let (x, rate) = p_signal(bit_rate, 6.0, false, 0.0, 15.0);
            assert!(look(&x, rate, 12_000.0, 0.0).is_none(), "{bit_rate}");
        }
        let (x, rate) = p_signal(1200, 6.0, true, 0.0, 15.0);
        assert!(look(&x[..(2.0 * rate) as usize], rate, 12_000.0, 0.0).is_none());
        assert!(look(&x, rate, LOOK_MAX_HZ + 1.0, 0.0).is_none());
        assert!(look(&x, rate, 12_000.0, 0.0).is_some());
        // Too slow a baseband for any channel: not interpolated.
        assert!(look(&x, 4.0, 4.0, 0.0).is_none());
    }

    /// A narrow VFO's few samples a second (too few for the receiver to
    /// lock) are interpolated first.
    #[test]
    fn a_look_in_a_narrow_vfo() {
        let (x, rate) = p_signal(600, 6.0, true, 50.0, 12.0);
        // 9.6 kS/s down to 4.8: a two-tap average is filter enough here.
        let x: Vec<Iq> = x
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| (c[0] + c[1]) * 0.5)
            .collect();
        let f = look(&x, rate / 2.0, 2000.0, 0.0).expect("named");
        assert_eq!(f.bit_rate, 600);
    }

    #[test]
    fn interpolation_keeps_a_tone() {
        let tone = |n: usize, f: f64| -> Vec<Iq> {
            (0..n)
                .map(|k| Iq::from_polar(1.0, (std::f64::consts::TAU * f * k as f64) as f32))
                .collect()
        };
        for f in [0.1, -0.2] {
            let y = interpolate(&tone(1000, f), 3);
            for (a, b) in y.iter().zip(tone(3000, f / 3.0)) {
                assert!((a - b).norm() < 1e-3, "{a} {b}");
            }
        }
    }

    #[test]
    fn vfo_widths_fit_the_channels() {
        assert_eq!(vfo_width(Some(symbol_rate(600))), 4000.0);
        assert_eq!(vfo_width(Some(symbol_rate(1200))), 4000.0);
        assert_eq!(vfo_width(Some(symbol_rate(8400))), 12_000.0);
        assert_eq!(vfo_width(Some(symbol_rate(10_500))), 12_000.0);
        assert_eq!(vfo_width(Some(symbol_rate(21_000))), 25_000.0);
    }

    #[test]
    fn rates_follow_the_width() {
        assert_eq!(rates_for(2000.0), [600, 1200]);
        assert!(!rates_for(10_000.0).contains(&21_000));
        assert_eq!(rates_for(25_000.0)[0], 21_000);
    }

    #[test]
    fn noise_is_not_aero() {
        // Six seconds of noise at 48 kS/s: nothing is named or logged.
        let mut s = AeroSession::new(48_000.0, 10_000.0);
        let mut seed = 7u32;
        let mut noise = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5
        };
        for _ in 0..60 {
            let block: Vec<Iq> = (0..4800).map(|_| Iq::new(noise(), noise())).collect();
            // Lossless: the worker (a thread of its own) gets every block.
            s.push(&block, true);
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
        s.push(&[], true);
        let v = s.view();
        assert!(v.searching && !v.locked, "{v:?}");
        assert_eq!(v.line_count, 0);
        assert_eq!(v.message, "Aero: looking for a carrier");
    }

    #[test]
    fn a_line_in_words() {
        let mut l = AeroLine {
            seconds: 12.5,
            aes: Some(0x8963E6),
            ges: Some(0x90),
            title: "ACARS A6-EDA label H1 block 2".into(),
            text: "line one\r\n\r\n line two\n".into(),
            message: true,
        };
        assert_eq!(
            in_a_line(&l),
            "ACARS A6-EDA label H1 block 2 · line one / line two"
        );
        l.text = "\r\n".into();
        assert_eq!(in_a_line(&l), l.title);
    }

    /// Record writes a JSON record a line, and the text is in the card only.
    #[test]
    fn record_writes_json_lines() {
        let dir = std::env::temp_dir().join(format!("decsat-aero-{}", std::process::id()));
        let mut s = AeroSession::new(48_000.0, 10_000.0);
        s.set_recording(true, &dir, "t");
        let mut bytes = [0u8; 12];
        bytes[..5].copy_from_slice(&[0x62, 0x04, 0x00, 0x62, 0xD0]);
        for seconds in [1.0, 2.0] {
            s.events_tx
                .send(Event::Unit {
                    channel: 1,
                    kind: Kind::P(1200),
                    seconds,
                    bytes,
                    name: "acknowledge",
                })
                .unwrap();
        }
        s.push(&[], true);
        let v = s.view();
        assert_eq!(v.line_count, 2);
        let (path, size) = v.recording.expect("recording");
        assert_eq!(path.extension().unwrap(), "jsonl");
        s.set_recording(false, &dir, "t");
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(text.len() as u64, size);
        let recs: Vec<serde_json::Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(recs.len(), 2);
        assert_eq!(recs[0]["aes"], "040062");
        assert_eq!(recs[0]["bit_rate"], 1200);
        assert_eq!(recs[0]["direction"], "to_aircraft");
        assert_eq!(recs[1]["seconds"], 2.0);
    }

    /// With the voice off a call opens no sound device; turned off while
    /// one plays, the player goes. (The speech here is silence.)
    #[test]
    fn calls_obey_the_voice_setting() {
        let mut s = AeroSession::new(48_000.0, 10_000.0);
        let call = |s: &mut AeroSession, on| {
            s.set_voice(on);
            s.events_tx
                .send(Event::Voice {
                    channel: 1,
                    pcm: vec![0; 160],
                })
                .unwrap();
            s.push(&[], true);
            // A machine with no sound device has the error in its place.
            s.player.is_some() || s.audio_error.is_some()
        };
        assert!(!call(&mut s, false));
        assert!(call(&mut s, true));
        assert!(!call(&mut s, false));
    }
}
