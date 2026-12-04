// made by CasualArclamp
//! An SDR++ server as a receiver: `sdrpp --server` on the machine that has
//! the radio (a Raspberry Pi at the dish, say), DecSAT here.
//!
//! Unlike the headerless stream of [`crate::net`], the server says its sample
//! rate, takes a frequency, and sends the menu of its radio (source, sample
//! rate, gains…) for the client to show and change ([`menu`]). One client at
//! a time: a second one is told to go away.
//!
//! The protocol is SDR++'s (`core/src/server_protocol.h`, `core/src/server.cpp`
//! and `source_modules/sdrpp_server_source/src/sdrpp_server_client.cpp`,
//! GPL-3.0, Alexandre Rouma); this is a Rust reading of it. Everything is
//! little-endian. A packet is
//!
//! ```text
//! u32 type, u32 size (these 8 bytes included), then size − 8 bytes
//! ```
//!
//! and a command or its acknowledgement starts its body with a `u32` command
//! number. Baseband comes one packet for each buffer of the server's radio:
//! `u16` 0, `u16` sample type, `f32` scale, then I/Q pairs of int8, int16 (to
//! be multiplied by scale / 128 or scale / 32768) or float32. With
//! compression on, that whole body is one Zstandard frame.
//!
//! Two parts, as the GUI needs them: [`SdrppControl`] is the connection (the
//! menu can be shown and set while the radio is stopped, and most radios let
//! the source and the rate be changed only then); [`SdrppSource`] is the
//! running radio, an [`IqSource`] for the engine. Dropping the source stops
//! the radio; the connection stays until the last control is dropped.

pub mod menu;
#[cfg(test)]
mod tests;

use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use decsat_core::{Error, Iq, Result};

use crate::IqSource;
pub use menu::{Value, Widget};

/// The port `sdrpp --server` listens on unless `--port` says otherwise.
pub const DEFAULT_PORT: u16 = 5259;

/// Buffers the reader may queue for the consumer before dropping.
const QUEUE: usize = 64;
/// How often the reader looks at its stop flag, and the consumer waits before
/// handing back silence.
const POLL: Duration = Duration::from_millis(100);
/// Samples of silence a read returns while nothing arrives.
const IDLE_SAMPLES: usize = 256;
/// Once samples flow, how long none may come before a read hands back
/// silence. Gaps shorter than this are the sender's bursts (rtl_tcp sends
/// 256 KB at a time, 128 ms apart at 1.024 MS/s), and silence spliced into
/// them moved the symbol timing: a 1200 Bd carrier never found a frame.
const STALL: Duration = Duration::from_secs(1);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// How long the server may take to answer (SDR++ waits 10 s; a radio that
/// opens slowly holds the answer back).
const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);
/// The largest packet (`SERVER_MAX_PACKET_SIZE`: a stream buffer of 1 000 000
/// complex floats, twice).
const MAX_PACKET: usize = 16_000_000;
/// The largest baseband body: a stream buffer and its 8-byte header.
const MAX_BASEBAND: usize = 8_000_008;

// `server::PacketType`.
const PACKET_COMMAND: u32 = 0;
const PACKET_COMMAND_ACK: u32 = 1;
const PACKET_BASEBAND: u32 = 2;
const PACKET_BASEBAND_COMPRESSED: u32 = 3;
const PACKET_ERROR: u32 = 6;

// `server::Command`.
const CMD_GET_UI: u32 = 0x00;
const CMD_UI_ACTION: u32 = 0x01;
const CMD_START: u32 = 0x02;
const CMD_STOP: u32 = 0x03;
const CMD_SET_FREQUENCY: u32 = 0x04;
const CMD_SET_SAMPLE_TYPE: u32 = 0x06;
const CMD_SET_COMPRESSION: u32 = 0x07;
const CMD_SET_SAMPLERATE: u32 = 0x80;
const CMD_DISCONNECT: u32 = 0x81;

fn sdrpp_err(e: impl std::fmt::Display) -> Error {
    Error::Other(format!("SDR++ server: {e}"))
}

/// What the server puts on the wire for each sample (`dsp::compression::PCMType`).
/// The server scales each buffer to its own peak first, so int8 keeps small
/// signals: 8 bits of what the buffer holds, not of full scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SdrppSample {
    Int8,
    Int16,
    Float32,
}

impl SdrppSample {
    pub const ALL: [SdrppSample; 3] = [SdrppSample::Int8, SdrppSample::Int16, SdrppSample::Float32];

    fn wire(self) -> u8 {
        match self {
            SdrppSample::Int8 => 0,
            SdrppSample::Int16 => 1,
            SdrppSample::Float32 => 2,
        }
    }

    /// Bytes on the link for each complex sample.
    pub const fn bytes_per_sample(self) -> usize {
        match self {
            SdrppSample::Int8 => 2,
            SdrppSample::Int16 => 4,
            SdrppSample::Float32 => 8,
        }
    }

    /// SDR++'s name, lower case.
    pub fn label(self) -> &'static str {
        match self {
            SdrppSample::Int8 => "int8",
            SdrppSample::Int16 => "int16",
            SdrppSample::Float32 => "float32",
        }
    }

    pub fn parse(s: &str) -> Option<SdrppSample> {
        Some(match s.to_ascii_lowercase().as_str() {
            "int8" | "cs8" | "s8" | "i8" => SdrppSample::Int8,
            "int16" | "cs16" | "s16" | "i16" => SdrppSample::Int16,
            "float32" | "cf32" | "f32" | "float" => SdrppSample::Float32,
            _ => return None,
        })
    }
}

/// How the radio is started.
#[derive(Debug, Clone, PartialEq)]
pub struct SdrppSettings {
    /// `HOST` or `HOST:PORT` (port 5259 if none).
    pub addr: String,
    pub sample: SdrppSample,
    /// Zstandard on the link. It costs CPU at both ends and gains little on
    /// noise; it helps a slow link carry int16 of a quiet band.
    pub compression: bool,
    /// The frequency to tune to, Hz; 0 leaves the server where it is.
    pub center_hz: f64,
}

impl Default for SdrppSettings {
    /// A server on this machine, with the sample type SDR++ itself starts on.
    fn default() -> Self {
        SdrppSettings {
            addr: "127.0.0.1".into(),
            sample: SdrppSample::Int16,
            compression: false,
            center_hz: 0.0,
        }
    }
}

/// `HOST`, `HOST:PORT` or `sdrpp://HOST:PORT` as `HOST:PORT`.
pub fn with_port(addr: &str) -> Result<String> {
    let addr = addr.trim();
    let addr = addr.strip_prefix("sdrpp://").unwrap_or(addr);
    let addr = addr.trim_end_matches('/');
    if addr.is_empty() {
        return Err(sdrpp_err("give the server's address (HOST or HOST:PORT)"));
    }
    // An IPv6 address has colons of its own: "[::1]:5259" has its port after
    // the bracket, "::1" has none.
    let has_port = match addr.rsplit_once(':') {
        Some((host, port)) => {
            port.parse::<u16>().is_ok() && (!host.contains(':') || host.ends_with(']'))
        }
        None => false,
    };
    Ok(if has_port {
        addr.to_string()
    } else if addr.contains(':') && !addr.starts_with('[') {
        format!("[{addr}]:{DEFAULT_PORT}")
    } else {
        format!("{addr}:{DEFAULT_PORT}")
    })
}

/// The menu and the count of menus received, for [`SdrppControl::menu`].
#[derive(Default)]
struct MenuState {
    generation: u64,
    widgets: Vec<Widget>,
}

/// What the reader thread and the handles share.
struct Shared {
    stop: AtomicBool,
    /// False once the connection is over.
    open: AtomicBool,
    /// Bytes received, all packets.
    bytes: AtomicU64,
    overflows: AtomicU64,
    /// The server's sample rate, Hz, as `f64` bits; 0 until it says.
    rate_bits: AtomicU64,
    /// The frequency last asked for, Hz, as `f64` bits.
    center_bits: AtomicU64,
    /// Set by a tune; the source then drops what came before it.
    retuned: AtomicBool,
    /// Whether a source has the radio started.
    streaming: AtomicBool,
    menu: Mutex<MenuState>,
    /// Told of each new menu and of the connection's end.
    menu_cv: Condvar,
    /// Why the connection ended, or the server's last complaint.
    note: Mutex<String>,
}

impl Shared {
    fn rate(&self) -> f64 {
        f64::from_bits(self.rate_bits.load(Ordering::Relaxed))
    }
}

/// The connection. Dropped (with the last [`SdrppControl`] and the source)
/// it stops the reader thread and closes the socket.
struct Conn {
    /// The sending half. Rust note: a `TcpStream` can be cloned into two
    /// handles on one socket; the reader thread has the other.
    writer: Mutex<TcpStream>,
    shared: Arc<Shared>,
    /// Baseband bodies from the reader. Behind a mutex so that the source,
    /// made anew at each Start, can borrow it; one source reads at a time.
    baseband: Mutex<Receiver<Vec<u8>>>,
    addr: String,
}

impl Drop for Conn {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        // Unblocks the reader's `read` at once.
        if let Ok(w) = self.writer.lock() {
            let _ = w.shutdown(Shutdown::Both);
        }
    }
}

impl Conn {
    fn send(&self, kind: u32, body: &[u8]) -> Result<()> {
        let mut p = Vec::with_capacity(8 + body.len());
        p.extend_from_slice(&kind.to_le_bytes());
        p.extend_from_slice(&((8 + body.len()) as u32).to_le_bytes());
        p.extend_from_slice(body);
        // One write for the whole packet, so two threads' packets never mix.
        self.writer
            .lock()
            .unwrap()
            .write_all(&p)
            .map_err(|e| sdrpp_err(format!("the connection failed: {e}")))
    }

    fn command(&self, cmd: u32, data: &[u8]) -> Result<()> {
        let mut body = Vec::with_capacity(4 + data.len());
        body.extend_from_slice(&cmd.to_le_bytes());
        body.extend_from_slice(data);
        self.send(PACKET_COMMAND, &body)
    }
}

/// Fill `buf` from the socket. `Ok(false)` when the peer closed or the stop
/// flag was set. Rust note: `read_exact` cannot be used with a read timeout,
/// because a timeout in the middle loses the bytes already read.
fn read_full(s: &mut TcpStream, buf: &mut [u8], stop: &AtomicBool) -> std::io::Result<bool> {
    let mut got = 0;
    while got < buf.len() {
        if stop.load(Ordering::Relaxed) {
            return Ok(false);
        }
        match s.read(&mut buf[got..]) {
            Ok(0) => return Ok(false),
            Ok(n) => got += n,
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

/// The reader thread: every packet the server sends.
fn reader(mut s: TcpStream, shared: Arc<Shared>, tx: SyncSender<Vec<u8>>) {
    let end = run_reader(&mut s, &shared, &tx);
    shared.open.store(false, Ordering::Relaxed);
    if !shared.stop.load(Ordering::Relaxed) {
        *shared.note.lock().unwrap() = match end {
            Ok(()) => "the server closed the connection".into(),
            Err(e) => e,
        };
    }
    // Wake whoever waits for a menu; dropping `tx` ends the source's stream.
    let _guard = shared.menu.lock().unwrap();
    shared.menu_cv.notify_all();
}

fn run_reader(
    s: &mut TcpStream,
    shared: &Shared,
    tx: &SyncSender<Vec<u8>>,
) -> std::result::Result<(), String> {
    // A server that closes with our commands unread resets the connection
    // (Windows reports that as an error, not as an end): the same thing.
    let io = |e: std::io::Error| match e.kind() {
        ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted => {
            "the server closed the connection".to_string()
        }
        _ => format!("the connection failed: {e}"),
    };
    let mut body = Vec::new();
    loop {
        let mut head = [0u8; 8];
        if !read_full(s, &mut head, &shared.stop).map_err(io)? {
            return Ok(());
        }
        let kind = u32::from_le_bytes([head[0], head[1], head[2], head[3]]);
        let size = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
        if !(8..=MAX_PACKET).contains(&size) {
            return Err(format!(
                "a packet of {size} bytes: not an SDR++ server, or the stream lost its place"
            ));
        }
        body.resize(size - 8, 0);
        if !read_full(s, &mut body, &shared.stop).map_err(io)? {
            return Ok(());
        }
        shared.bytes.fetch_add(size as u64, Ordering::Relaxed);
        match kind {
            PACKET_BASEBAND | PACKET_BASEBAND_COMPRESSED => {
                if !shared.streaming.load(Ordering::Relaxed) {
                    continue; // what was in flight when the radio stopped
                }
                let buf = if kind == PACKET_BASEBAND {
                    std::mem::take(&mut body)
                } else {
                    match decompress(&body) {
                        Some(b) => b,
                        None => continue,
                    }
                };
                match tx.try_send(buf) {
                    Ok(()) => {}
                    Err(TrySendError::Full(_)) => {
                        shared.overflows.fetch_add(1, Ordering::Relaxed);
                    }
                    // The connection's owner has gone.
                    Err(TrySendError::Disconnected(_)) => return Ok(()),
                }
            }
            PACKET_COMMAND | PACKET_COMMAND_ACK if body.len() >= 4 => {
                let cmd = u32::from_le_bytes([body[0], body[1], body[2], body[3]]);
                let data = &body[4..];
                match (kind, cmd) {
                    (PACKET_COMMAND, CMD_SET_SAMPLERATE) if data.len() == 8 => {
                        let rate = f64::from_le_bytes(data.try_into().unwrap());
                        shared.rate_bits.store(rate.to_bits(), Ordering::Relaxed);
                    }
                    (PACKET_COMMAND, CMD_DISCONNECT) => {
                        return Err("the server is busy: another client is connected".into());
                    }
                    (PACKET_COMMAND_ACK, CMD_GET_UI | CMD_UI_ACTION) => {
                        let parsed = menu::parse(data);
                        let mut m = shared.menu.lock().unwrap();
                        match parsed {
                            Ok(w) => m.widgets = w,
                            // Keep the menu there was; say why it is stale.
                            Err(e) => *shared.note.lock().unwrap() = e.to_string(),
                        }
                        m.generation += 1;
                        shared.menu_cv.notify_all();
                    }
                    _ => {}
                }
            }
            PACKET_ERROR => {
                let what = match body.first() {
                    Some(1) => "invalid packet",
                    Some(2) => "invalid command",
                    Some(3) => "invalid argument",
                    _ => "unknown error",
                };
                *shared.note.lock().unwrap() = format!("the server answered \"{what}\"");
            }
            _ => {}
        }
    }
}

/// One Zstandard frame into bytes. `None` for a frame that does not decode
/// (it is dropped, as SDR++ does) or that is larger than any baseband body.
fn decompress(frame: &[u8]) -> Option<Vec<u8>> {
    // The second argument bounds what a bad frame can make this allocate.
    zstd::bulk::decompress(frame, MAX_BASEBAND).ok()
}

/// Append the samples of one baseband body to `out`
/// (`SampleStreamDecompressor::process`).
fn baseband_to_iq(body: &[u8], out: &mut Vec<Iq>) {
    let Some((head, data)) = body.split_at_checked(8) else {
        return;
    };
    let kind = u16::from_le_bytes([head[2], head[3]]);
    let scale = f32::from_le_bytes([head[4], head[5], head[6], head[7]]);
    match kind {
        0 => {
            let k = scale / 128.0;
            let (pairs, _) = data.as_chunks::<2>();
            out.extend(
                pairs
                    .iter()
                    .map(|p| Iq::new(p[0] as i8 as f32 * k, p[1] as i8 as f32 * k)),
            );
        }
        1 => {
            let k = scale / 32768.0;
            let (pairs, _) = data.as_chunks::<4>();
            out.extend(pairs.iter().map(|p| {
                Iq::new(
                    i16::from_le_bytes([p[0], p[1]]) as f32 * k,
                    i16::from_le_bytes([p[2], p[3]]) as f32 * k,
                )
            }));
        }
        2 => {
            let (pairs, _) = data.as_chunks::<8>();
            out.extend(pairs.iter().map(|p| {
                Iq::new(
                    f32::from_le_bytes([p[0], p[1], p[2], p[3]]),
                    f32::from_le_bytes([p[4], p[5], p[6], p[7]]),
                )
            }));
        }
        _ => {}
    }
}

/// The connection to an SDR++ server: its menu, its rate, its tuning. Cheap
/// to clone; the connection closes when the last clone (and the source) is
/// dropped.
#[derive(Clone)]
pub struct SdrppControl {
    conn: Arc<Conn>,
}

impl SdrppControl {
    /// Connect and fetch the menu. The radio stays stopped.
    pub fn connect(addr: &str) -> Result<SdrppControl> {
        let addr = with_port(addr)?;
        let sock = addr
            .to_socket_addrs()
            .map_err(|e| sdrpp_err(format!("{addr}: {e}")))?
            .next()
            .ok_or_else(|| sdrpp_err(format!("{addr}: no address")))?;
        let stream = TcpStream::connect_timeout(&sock, CONNECT_TIMEOUT).map_err(|e| {
            sdrpp_err(format!(
                "nothing to connect to at {addr} ({e}). Is `sdrpp --server` running there?"
            ))
        })?;
        // Commands are a few bytes each; without this each waits for the
        // answer to the one before (Nagle's algorithm).
        let _ = stream.set_nodelay(true);
        let rd = stream.try_clone().map_err(sdrpp_err)?;
        rd.set_read_timeout(Some(POLL)).map_err(sdrpp_err)?;
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            open: AtomicBool::new(true),
            bytes: AtomicU64::new(0),
            overflows: AtomicU64::new(0),
            rate_bits: AtomicU64::new(0),
            center_bits: AtomicU64::new(0),
            retuned: AtomicBool::new(false),
            streaming: AtomicBool::new(false),
            menu: Mutex::new(MenuState::default()),
            menu_cv: Condvar::new(),
            note: Mutex::new(String::new()),
        });
        let (tx, rx) = mpsc::sync_channel(QUEUE);
        let for_thread = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("sdrpp-server-rx".into())
            .spawn(move || reader(rd, for_thread, tx))
            .map_err(|e| sdrpp_err(format!("cannot start the reader: {e}")))?;
        let control = SdrppControl {
            conn: Arc::new(Conn {
                writer: Mutex::new(stream),
                shared,
                baseband: Mutex::new(rx),
                addr,
            }),
        };
        // A client that went away without a Stop leaves the server's menu
        // locked as if the radio ran: stop first. The menu's answer also
        // shows that this is an SDR++ server and that it is free.
        let hello = control
            .conn
            .command(CMD_STOP, &[])
            .and_then(|()| control.refresh_and_wait(ANSWER_TIMEOUT));
        if let Err(e) = hello {
            // A busy server says so and hangs up, and the write above can
            // fail before the reader has read that: its reason is the better
            // one, so give it a moment.
            let deadline = Instant::now() + Duration::from_millis(500);
            while control.is_open() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            let note = control.note();
            return Err(if note.is_empty() { e } else { sdrpp_err(note) });
        }
        Ok(control)
    }

    fn shared(&self) -> &Shared {
        &self.conn.shared
    }

    /// `HOST:PORT` of the server.
    pub fn addr(&self) -> &str {
        &self.conn.addr
    }

    /// Whether the connection is alive.
    pub fn is_open(&self) -> bool {
        self.shared().open.load(Ordering::Relaxed)
    }

    /// Why the connection ended, or the server's last complaint; empty if
    /// there is none.
    pub fn note(&self) -> String {
        self.shared().note.lock().unwrap().clone()
    }

    /// The server's sample rate, Hz. It changes when the menu's source or
    /// rate is changed; a running [`SdrppSource`] keeps the rate it started
    /// with, so its owner starts a new one when this differs.
    pub fn sample_rate(&self) -> f64 {
        self.shared().rate()
    }

    /// Whether a source has the radio started.
    pub fn streaming(&self) -> bool {
        self.shared().streaming.load(Ordering::Relaxed)
    }

    /// Bytes received since the connection opened.
    pub fn bytes(&self) -> u64 {
        self.shared().bytes.load(Ordering::Relaxed)
    }

    /// Buffers dropped because the consumer fell behind.
    pub fn overflows(&self) -> u64 {
        self.shared().overflows.load(Ordering::Relaxed)
    }

    /// The count of menus received: it goes up when [`Self::menu`] has news.
    pub fn menu_generation(&self) -> u64 {
        self.shared().menu.lock().unwrap().generation
    }

    /// The menu as last received, and its generation.
    pub fn menu(&self) -> (u64, Vec<Widget>) {
        let m = self.shared().menu.lock().unwrap();
        (m.generation, m.widgets.clone())
    }

    /// Ask for the menu again; it arrives later ([`Self::menu_generation`]).
    pub fn refresh_menu(&self) -> Result<()> {
        self.conn.command(CMD_GET_UI, &[])
    }

    /// Send `cmd` (which the server answers with a menu) and wait for it.
    fn menu_command(&self, cmd: u32, data: &[u8], timeout: Duration) -> Result<()> {
        let shared = self.shared();
        let before = shared.menu.lock().unwrap().generation;
        self.conn.command(cmd, data)?;
        let deadline = Instant::now() + timeout;
        let mut m = shared.menu.lock().unwrap();
        // Rust note: a condition variable gives the lock up while it waits
        // and can wake for no reason, hence the loop on the condition.
        while m.generation == before {
            if !shared.open.load(Ordering::Relaxed) {
                drop(m);
                return Err(sdrpp_err(self.note()));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(sdrpp_err(format!(
                    "no answer from {} in {} s (is it an SDR++ server?)",
                    self.conn.addr,
                    timeout.as_secs()
                )));
            }
            m = shared.menu_cv.wait_timeout(m, left).unwrap().0;
        }
        Ok(())
    }

    fn refresh_and_wait(&self, timeout: Duration) -> Result<()> {
        self.menu_command(CMD_GET_UI, &[], timeout)
    }

    /// Set the widget `id` of the menu. The server answers with the menu as
    /// the change left it, which arrives later ([`Self::menu_generation`]).
    pub fn action(&self, id: &str, value: &Value) -> Result<()> {
        // SDR++ asks for the menu back only where the server marked the
        // widget; asking always costs a few hundred bytes and shows what the
        // server made of the value (a gain it rounded, say).
        self.conn
            .command(CMD_UI_ACTION, &menu::action_bytes(id, value, true))
    }

    /// [`Self::action`], then wait for the server to have applied it. The
    /// server sends a changed sample rate before its answer, so
    /// [`Self::sample_rate`] is current afterwards.
    pub fn action_wait(&self, id: &str, value: &Value) -> Result<()> {
        self.menu_command(
            CMD_UI_ACTION,
            &menu::action_bytes(id, value, true),
            ANSWER_TIMEOUT,
        )
    }

    /// Tune the server's radio to `hz`. A running source throws away what
    /// arrives before the tune took effect.
    pub fn tune(&self, hz: f64) -> Result<()> {
        self.conn.command(CMD_SET_FREQUENCY, &hz.to_le_bytes())?;
        self.shared()
            .center_bits
            .store(hz.to_bits(), Ordering::Relaxed);
        self.shared().retuned.store(true, Ordering::Release);
        Ok(())
    }
}

/// A started SDR++ server radio. Dropping it stops the radio and leaves the
/// connection to its [`SdrppControl`]s.
pub struct SdrppSource {
    control: SdrppControl,
    sample: SdrppSample,
    compression: bool,
    /// The server's rate when the radio started.
    rate: f64,
    /// Buffers still to be thrown away after a retune.
    skip: u32,
    /// When the last samples came: until a [`STALL`] after it, a read
    /// waits for more rather than hand back silence.
    last_data: Option<Instant>,
    ended: bool,
}

impl SdrppSource {
    /// Connect to the server and start its radio as it is set up.
    pub fn open(settings: &SdrppSettings) -> Result<Self> {
        Self::start(&SdrppControl::connect(&settings.addr)?, settings)
    }

    /// Start the radio of a connected server. `settings.addr` is not used.
    pub fn start(control: &SdrppControl, settings: &SdrppSettings) -> Result<Self> {
        let conn = &control.conn;
        if !control.is_open() {
            return Err(sdrpp_err(control.note()));
        }
        if conn.shared.streaming.swap(true, Ordering::AcqRel) {
            return Err(sdrpp_err("the radio is already started"));
        }
        let begin = || -> Result<f64> {
            let rate = control.sample_rate();
            if rate.is_nan() || rate <= 0.0 {
                return Err(sdrpp_err("the server has not said its sample rate"));
            }
            // What an earlier run left in the queue.
            let rx = conn.baseband.lock().unwrap();
            while rx.try_recv().is_ok() {}
            drop(rx);
            conn.command(CMD_SET_SAMPLE_TYPE, &[settings.sample.wire()])?;
            conn.command(CMD_SET_COMPRESSION, &[settings.compression as u8])?;
            if settings.center_hz > 0.0 {
                conn.command(CMD_SET_FREQUENCY, &settings.center_hz.to_le_bytes())?;
                conn.shared
                    .center_bits
                    .store(settings.center_hz.to_bits(), Ordering::Relaxed);
            }
            conn.shared.retuned.store(false, Ordering::Relaxed);
            conn.command(CMD_START, &[])?;
            // The menu greys out what cannot change while the radio runs.
            control.refresh_menu()?;
            Ok(rate)
        };
        match begin() {
            Ok(rate) => Ok(SdrppSource {
                control: control.clone(),
                sample: settings.sample,
                compression: settings.compression,
                rate,
                skip: 0,
                last_data: None,
                ended: false,
            }),
            Err(e) => {
                conn.shared.streaming.store(false, Ordering::Release);
                Err(e)
            }
        }
    }

    pub fn control(&self) -> SdrppControl {
        self.control.clone()
    }
}

impl Drop for SdrppSource {
    fn drop(&mut self) {
        let conn = &self.control.conn;
        conn.shared.streaming.store(false, Ordering::Release);
        // If the connection has gone there is nobody to tell.
        let _ = conn.command(CMD_STOP, &[]);
        let _ = self.control.refresh_menu();
    }
}

impl IqSource for SdrppSource {
    fn read(&mut self, out: &mut Vec<Iq>) -> Result<usize> {
        out.clear();
        if self.ended {
            return Ok(0);
        }
        let conn = Arc::clone(&self.control.conn);
        let rx = conn.baseband.lock().unwrap();
        if conn.shared.retuned.swap(false, Ordering::Acquire) {
            while rx.try_recv().is_ok() {}
            self.skip = 4;
        }
        loop {
            match rx.recv_timeout(POLL) {
                Ok(body) => {
                    if self.skip > 0 {
                        self.skip -= 1;
                    } else {
                        baseband_to_iq(&body, out);
                    }
                    if !out.is_empty() {
                        self.last_data = Some(Instant::now());
                        return Ok(out.len());
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    // Between a flowing sender's bursts: wait on.
                    if self.last_data.is_some_and(|t| t.elapsed() < STALL) {
                        continue;
                    }
                    // Nothing yet, or the sender stopped: silence, so the
                    // engine gets its turn.
                    out.resize(IDLE_SAMPLES, Iq::new(0.0, 0.0));
                    return Ok(out.len());
                }
                Err(RecvTimeoutError::Disconnected) => {
                    self.ended = true;
                    return Err(sdrpp_err(self.control.note()));
                }
            }
        }
    }

    fn sample_rate(&self) -> f64 {
        self.rate
    }

    fn center_freq(&self) -> f64 {
        f64::from_bits(self.control.shared().center_bits.load(Ordering::Relaxed))
    }

    fn describe(&self) -> String {
        format!(
            "SDR++ server {} — {:.3} MS/s, {}{}",
            self.control.addr(),
            self.rate / 1e6,
            self.sample.label(),
            if self.compression { ", zstd" } else { "" }
        )
    }

    fn is_live(&self) -> bool {
        true
    }
}
