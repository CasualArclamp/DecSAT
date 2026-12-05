//! The packets of a frame: framing, checksums, multiframe packets, and the
//! fields of each type. See `docs/DESIGN.md` §3f, *Packet layer*.
//!
//! The field layouts are SatDump's (`inmarsat_support/stdc/
//! packets_structs.h`), checked on frames of the NCS and seven LES TDMs
//! (2026-12-04), with its faults put right where the bytes showed them:
//!
//! - Frequencies are channel numbers of 2.5 kHz. A downlink channel *n* is
//!   1525.0 + (*n* − 6000) · 0.0025 MHz: channel 12580 is the AOR-E NCS on
//!   1541.450 MHz, and the station lists put LES 112 on 1539.505 MHz and
//!   LES 104 on 1539.595, where they are received. SatDump's are 0.5 MHz
//!   high. An uplink channel is 101.5 MHz above (Inmarsat's L-band duplex
//!   spacing), as SatDump has it; it cannot be checked from the ground.
//! - A station list's channel is bytes 4–5 of the entry (SatDump reads
//!   byte 4 twice).
//! - A Login Acknowledgement's channel is bytes 5–6 and its network
//!   version byte 7 (SatDump reads byte 6 for both), and a short one
//!   (9 bytes) has no station list.
//! - An Acknowledgement's errored packet numbers start at byte 10, and a
//!   Logical Channel Assignment's slot is in its a.m./p.m. byte.
//! - A long header's second length byte moves the fields one on.
//! - Message Data's text runs to the checksum, last byte included.
//! - The LES name table's `012`, `021` and `044` are LES 12, 21 and 44, not
//!   octal.
//!
//! Every field shown is also in the packet's bytes, which are always kept.

use serde::Serialize;

use crate::frame::FRAME_BYTES;

/// How a packet's header gives its length.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Form {
    /// `0ttt llll`: type 0–7, length 1–16.
    Short,
    /// `10tt tttt` and a length byte.
    Medium,
    /// `11tt tttt` and two length bytes.
    Long,
}

/// A packet's header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub kind: u8,
    pub form: Form,
    /// The whole packet, header and checksum included.
    pub len: usize,
}

/// The header at the start of `b`, if there are bytes enough to read it.
/// A 0x00 byte is a header too (a short packet of type 0, length 1): the
/// frame's end, which [`split`] tests for before calling this.
pub fn header(b: &[u8]) -> Option<Header> {
    let h = *b.first()?;
    Some(match h >> 6 {
        0 | 1 => Header {
            kind: (h >> 4) & 0x07,
            form: Form::Short,
            len: usize::from(h & 0x0F) + 1,
        },
        2 => Header {
            kind: h & 0x3F,
            form: Form::Medium,
            len: usize::from(*b.get(1)?) + 2,
        },
        _ => Header {
            kind: h & 0x3F,
            form: Form::Long,
            len: usize::from(u16::from_be_bytes([*b.get(1)?, *b.get(2)?])) + 3,
        },
    })
}

/// The checksum of a whole packet: C0 += B, C1 += C0 over its bytes, the
/// last two (the checksum's place) taken as 0; then C0 − C1 and C1 − 2·C0.
pub fn checksum(p: &[u8]) -> u16 {
    let (mut c0, mut c1) = (0u8, 0u8);
    let n = p.len().saturating_sub(2);
    for (k, &x) in p.iter().enumerate() {
        let x = if k >= n { 0 } else { x };
        c0 = c0.wrapping_add(x);
        c1 = c1.wrapping_add(c0);
    }
    u16::from_be_bytes([c0.wrapping_sub(c1), c1.wrapping_sub(c0.wrapping_mul(2))])
}

/// What a packet's checksum says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Check {
    Good,
    /// A checksum of 0: none was sent.
    Unsent,
    Bad,
}

/// The bytes of a packet of unknown type given in its line in words (all
/// are in [`Packet::bytes`]).
pub const SHOWN_BYTES: usize = 48;

/// One packet, as it was in the frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    /// Where it starts in the frame (in the first frame, for a packet put
    /// back together from a multiframe packet).
    pub offset: usize,
    pub kind: u8,
    pub form: Form,
    pub bytes: Vec<u8>,
    pub check: Check,
    /// Put back together from multiframe packets.
    pub reassembled: bool,
}

impl Packet {
    fn new(offset: usize, h: Header, bytes: &[u8]) -> Packet {
        let sent = u16::from_be_bytes([bytes[h.len - 2], bytes[h.len - 1]]);
        Packet {
            offset,
            kind: h.kind,
            form: h.form,
            bytes: bytes[..h.len].to_vec(),
            check: if sent == 0 {
                Check::Unsent
            } else if sent == checksum(&bytes[..h.len]) {
                Check::Good
            } else {
                Check::Bad
            },
            reassembled: false,
        }
    }

    /// The type's name.
    pub fn name(&self) -> &'static str {
        kind_name(self.kind)
    }

    /// The fields, read from the bytes. A packet with a bad checksum is
    /// read too (its fields may be wrong, and say so through
    /// [`Packet::check`]).
    pub fn fields(&self) -> Fields {
        Fields::read(self.kind, self.form, &self.bytes)
    }

    /// One line in words.
    pub fn describe(&self) -> String {
        let f = self.fields();
        let mut s = self.name().to_string();
        let text = f.describe();
        if !text.is_empty() {
            s.push_str(" · ");
            s.push_str(&text);
        }
        if matches!(f, Fields::Unknown) {
            let shown = &self.bytes[..self.bytes.len().min(SHOWN_BYTES)];
            s.push_str(&format!(
                " · {} bytes: {}{}",
                self.bytes.len(),
                hex(shown),
                if shown.len() < self.bytes.len() {
                    " …"
                } else {
                    ""
                }
            ));
        }
        match self.check {
            Check::Good => {}
            Check::Unsent => s.push_str(" · no checksum"),
            Check::Bad => s.push_str(" · BAD CHECKSUM"),
        }
        s
    }
}

/// How a frame's packets ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum End {
    /// A 0x00 header at this byte.
    Marker(usize),
    /// The packets filled the frame.
    Full,
    /// A header at this byte whose length runs past the frame or is too
    /// short for a checksum: what follows cannot be found.
    BadHeader(usize),
}

/// The packets of a frame, in order.
///
/// A packet whose checksum is bad does not end the frame (SatDump stops
/// there): the next is found by its length, as long as that stays inside
/// the frame. A header whose length does not end the frame.
///
/// A packet with no checksum (0) is taken as sent so only when packets
/// with good checksums come before it in the frame, every one; otherwise
/// as bad. After a bad packet, where the next begins rests on the bad
/// one's length; first in the frame, it stands in the Bulletin Board's
/// place. In a fade on the air (2026-12-05), 15 packets read "no
/// checksum" so, every one junk (14 after a bad packet, 1 a damaged
/// Bulletin Board); the 5 sent so on the NCS each followed good packets.
pub fn split(frame: &[u8]) -> (Vec<Packet>, End) {
    let mut out = Vec::new();
    let mut i = 0;
    // Every packet so far good (and there was one).
    let mut vouched = false;
    loop {
        if i >= frame.len() {
            return (out, End::Full);
        }
        if frame[i] == 0 {
            return (out, End::Marker(i));
        }
        match header(&frame[i..]) {
            Some(h) if h.len >= 3 && i + h.len <= frame.len() => {
                let mut p = Packet::new(i, h, &frame[i..]);
                if !vouched && p.check == Check::Unsent {
                    p.check = Check::Bad;
                }
                vouched = p.check == Check::Good && (out.is_empty() || vouched)
                    || vouched && p.check == Check::Unsent;
                out.push(p);
                i += h.len;
            }
            _ => return (out, End::BadHeader(i)),
        }
    }
}

/// The multiframe start packet (0x3D) and its continuations (0x3E).
pub const MULTIFRAME_START: u8 = 0x3D;
pub const MULTIFRAME_CONTINUE: u8 = 0x3E;

/// Puts packets larger than a frame back together. Each multiframe packet
/// carries a piece of the large packet between its 2-byte header and its
/// checksum; the large packet's own header, in the first piece, gives its
/// length. The large packet's checksum is not sent (each piece has its
/// own): the pieces come to its length less 2, as SatDump has it. On the
/// NCS, 2026-12-05, every EGC packet that crossed a frame was sent so (a
/// 254-byte packet in pieces of 10 and 242), and had been lost here.
#[derive(Debug, Default)]
pub struct Multiframe {
    /// The pieces so far, and where the first began.
    buf: Vec<u8>,
    offset: usize,
    want: Option<usize>,
    /// Every piece so far had a good checksum.
    pieces_good: bool,
    /// Large packets given up: a continuation with no start, or a start
    /// while one was still incomplete, or a bad piece.
    pub lost: u64,
}

impl Multiframe {
    pub fn new() -> Self {
        Self::default()
    }

    /// Take a packet: a multiframe piece is kept (and the large packet
    /// given back when whole); any other packet is given back unchanged.
    pub fn push(&mut self, p: Packet) -> Option<Packet> {
        let start = p.kind == MULTIFRAME_START;
        if !start && p.kind != MULTIFRAME_CONTINUE {
            return Some(p);
        }
        let ok = p.check != Check::Bad && p.bytes.len() >= 4 && p.form == Form::Medium;
        if start {
            if self.want.is_some() {
                self.lost += 1;
            }
            self.buf.clear();
            self.want = None;
            if !ok {
                self.lost += 1;
                return None;
            }
            self.buf.extend_from_slice(&p.bytes[2..p.bytes.len() - 2]);
            self.offset = p.offset;
            self.pieces_good = p.check == Check::Good;
            match header(&self.buf) {
                Some(h) if h.len >= 3 => self.want = Some(h.len),
                _ => {
                    self.lost += 1;
                    self.buf.clear();
                    return None;
                }
            }
        } else {
            if self.want.is_none() {
                self.lost += 1;
                return None;
            }
            if !ok {
                self.lost += 1;
                self.want = None;
                self.buf.clear();
                return None;
            }
            self.buf.extend_from_slice(&p.bytes[2..p.bytes.len() - 2]);
            self.pieces_good &= p.check == Check::Good;
        }
        let want = self.want?;
        if self.buf.len() < want - 2 {
            return None;
        }
        let h = header(&self.buf).expect("a header, checked at the start");
        let whole = if self.buf.len() >= want {
            // The checksum came too: it is checked.
            Packet::new(self.offset, h, &self.buf)
        } else {
            // Not sent: 0, the packet as good as its pieces.
            self.buf.resize(want, 0);
            let mut p = Packet::new(self.offset, h, &self.buf);
            if self.pieces_good {
                p.check = Check::Good;
            }
            p
        };
        let mut whole = whole;
        whole.reassembled = true;
        self.buf.clear();
        self.want = None;
        Some(whole)
    }
}

/// The name of a packet type (SatDump's names).
pub fn kind_name(kind: u8) -> &'static str {
    match kind {
        0x00 => "Acknowledgement Request",
        0x01 => "Announcement",
        0x02 => "Logical Channel Clear",
        0x03 => "Logical Channel Assignment",
        0x04 => "LES TDM Channel Descriptor",
        0x05 => "Network Monitor",
        0x06 => "Signalling Channel",
        0x07 => "Bulletin Board",
        0x10 => "Acknowledgement",
        0x11 => "Distress Alert Acknowledgement",
        0x12 => "Login Acknowledgement",
        0x13 => "Logout Acknowledgement",
        0x19 => "LES Forced Clear",
        0x1A => "Enhanced Data Report Acknowledgement",
        0x20 => "Distress Test Request",
        0x21 => "Area Poll",
        0x22 => "Group Poll",
        0x23 => "Individual Poll",
        0x24 => "Mobile to Base Station Poll",
        0x25 => "Mobile to Mobile Poll",
        0x28 => "Confirmation",
        0x29 => "Message Status",
        0x2A => "Message Data",
        0x2B => "Network Update",
        0x2C => "Request Status",
        0x2D => "Test Result",
        0x30 => "EGC, single header",
        0x31 => "EGC, double header part 1",
        0x32 => "EGC, double header part 2",
        0x3D => "Multiframe Start",
        0x3E => "Multiframe Continue",
        _ => "Unknown type",
    }
}

/// Bytes in hex, separated by spaces.
pub fn hex(b: &[u8]) -> String {
    let mut s = String::with_capacity(3 * b.len());
    for (i, x) in b.iter().enumerate() {
        if i > 0 {
            s.push(' ');
        }
        s.push_str(&format!("{x:02X}"));
    }
    s
}

/// A frequency given as a channel number of 2.5 kHz.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Channel(pub u16);

impl Channel {
    /// The channel number given when there is none.
    pub const NONE: u16 = 0xFFFF;

    /// MHz on the downlink (1.5 GHz), as received.
    pub fn downlink_mhz(self) -> f64 {
        1525.0 + (f64::from(self.0) - 6000.0) * 0.0025
    }

    /// MHz on the uplink (1.6 GHz): the downlink + 101.5 MHz.
    pub fn uplink_mhz(self) -> f64 {
        self.downlink_mhz() + 101.5
    }

    fn at(b: &[u8], i: usize) -> Channel {
        Channel(u16::from_be_bytes([b[i], b[i + 1]]))
    }
}

/// A land earth station: ocean region and LES number, as one byte (the
/// region in bits 7–6, the station in bits 5–0). In a JSON record:
/// `{"sat": 1, "les": 12, "number": 112, "region": "AOR-E", "name": …}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Station {
    pub sat: u8,
    pub les: u8,
}

impl Station {
    fn from_byte(b: u8) -> Station {
        Station {
            sat: b >> 6,
            les: b & 0x3F,
        }
    }

    /// The number as written: region × 100 + station (112 is LES 12 of
    /// AOR-E).
    pub fn number(self) -> u16 {
        u16::from(self.sat) * 100 + u16::from(self.les)
    }

    /// The station's name, from SatDump's table (some names are those of
    /// earlier operators).
    pub fn name(self) -> Option<&'static str> {
        les_name(self.number())
    }

    /// "112 Stratos Global (Burum), Netherlands", or "150".
    pub fn label(self) -> String {
        match self.name() {
            Some(n) => format!("{} {n}", self.number()),
            None => self.number().to_string(),
        }
    }
}

/// The ocean region of a satellite number.
pub fn region_name(sat: u8) -> &'static str {
    match sat {
        0 => "AOR-W",
        1 => "AOR-E",
        2 => "POR",
        3 => "IOR",
        _ => "?",
    }
}

fn les_name(n: u16) -> Option<&'static str> {
    Some(match n {
        1 | 101 | 201 | 301 => "Vizada-Telenor, USA",
        2 | 102 | 302 => "Stratos Global (Burum-2), Netherlands",
        202 => "Stratos Global (Auckland), New Zealand",
        3 | 103 | 203 | 303 => "KDDI, Japan",
        4 | 104 | 204 | 304 => "Vizada-Telenor, Norway",
        44 | 144 | 244 | 344 => "NCS",
        105 | 335 => "Telecom Italia, Italy",
        120 | 305 => "OTESAT, Greece",
        306 => "VSNL, India",
        110 | 310 => "Turk Telekom, Turkey",
        211 | 311 => "Beijing MCN, China",
        12 | 112 | 212 | 312 => "Stratos Global (Burum), Netherlands",
        114 => "Embratel, Brazil",
        116 | 316 => "Telekomunikacja Polska, Poland",
        117 | 217 | 317 => "Morsviazsputnik, Russia",
        21 | 121 | 221 | 321 => "Vizada (FT), France",
        127 | 327 => "Bezeq, Israel",
        210 | 328 => "Singapore Telecom, Singapore",
        330 => "VISHIPEL, Vietnam",
        _ => return None,
    })
}

/// A ship's terminal (MES) number, 24 bits.
fn mes(b: &[u8], i: usize) -> u32 {
    u32::from_be_bytes([0, b[i], b[i + 1], b[i + 2]])
}

/// The services a station offers (16 flags; the Signalling Channel has
/// the first 8).
pub const SERVICES: [&str; 16] = [
    "maritime distress alerting",
    "SafetyNET",
    "Inmarsat-C",
    "store and forward",
    "half duplex",
    "full duplex",
    "closed network",
    "FleetNET",
    "prefix S&F",
    "land mobile alerting",
    "Aero-C",
    "ITA2",
    "data",
    "basic X.400",
    "enhanced X.400",
    "low-power C MES",
];

/// The names of the services whose bit is set, most significant first.
pub fn services(bits: u16) -> Vec<&'static str> {
    (0..16)
        .filter(|i| bits & (0x8000 >> i) != 0)
        .map(|i| SERVICES[i])
        .collect()
}

/// A station of a Login Acknowledgement's or Network Update's list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListedStation {
    pub station: Station,
    /// Byte 1 of the entry (SatDump: "services start"; meaning unknown).
    pub byte1: u8,
    #[serde(serialize_with = "ser_services")]
    pub services: u16,
    /// Its TDM, if it gives one.
    #[serde(serialize_with = "ser_down_opt")]
    pub tdm: Option<Channel>,
}

fn stations(b: &[u8], from: usize, count: usize) -> Vec<ListedStation> {
    let end = b.len().saturating_sub(2);
    (0..count)
        .map(|k| from + 6 * k)
        .take_while(|&j| j + 6 <= end)
        .map(|j| ListedStation {
            station: Station::from_byte(b[j]),
            byte1: b[j + 1],
            services: u16::from_be_bytes([b[j + 2], b[j + 3]]),
            tdm: Some(Channel::at(b, j + 4)).filter(|c| c.0 != Channel::NONE),
        })
        .collect()
}

/// The Announcement's and Logical Channel Assignment's service code.
pub fn service_name(code: u8) -> &'static str {
    match code {
        0 => "store and forward",
        1 => "half duplex data",
        2 => "circuit-switched data (no ARQ)",
        3 => "circuit-switched data (ARQ)",
        0x0E => "message performance verification",
        _ => "unknown service",
    }
}

/// The direction of a call.
pub fn direction_name(code: u8) -> &'static str {
    match code {
        0 => "to the ship",
        1 => "from the ship",
        3 => "both ways",
        _ => "unknown direction",
    }
}

/// An EGC message's priority.
pub fn priority_name(code: u8) -> &'static str {
    match code {
        0 => "routine",
        1 => "safety",
        2 => "urgency",
        3 => "distress",
        _ => "?",
    }
}

/// An EGC message's service code: what it is and how it is addressed.
pub fn egc_service_name(code: u8) -> &'static str {
    match code {
        0x00 => "System, all ships (general call)",
        0x02 => "FleetNET, group call",
        0x04 => "SafetyNET, navigational, meteorological or piracy warning to a rectangular area",
        0x11 => "System, Inmarsat system message",
        0x13 => "SafetyNET, navigational, meteorological or piracy coastal warning",
        0x14 => "SafetyNET, shore-to-ship distress alert to a circular area",
        0x23 => "System, EGC system message",
        0x24 => "SafetyNET, navigational, meteorological or piracy warning to a circular area",
        0x31 => "SafetyNET, NAVAREA/METAREA warning, MET forecast or piracy warning",
        0x33 => "System, download group identity",
        0x34 => "SafetyNET, SAR coordination to a rectangular area",
        0x44 => "SafetyNET, SAR coordination to a circular area",
        0x72 => "FleetNET, chart correction service",
        0x73 => "SafetyNET, chart correction service for fixed areas",
        _ => "unknown EGC service",
    }
}

/// The length of an EGC address for a service code (SatDump's table).
pub fn egc_address_len(code: u8) -> usize {
    match code {
        0x00 => 3,
        0x11 | 0x31 => 4,
        0x02 | 0x72 => 5,
        0x13 | 0x23 | 0x33 | 0x73 => 6,
        0x04 | 0x14 | 0x24 | 0x34 | 0x44 => 7,
        _ => 3,
    }
}

/// A Request Status code.
pub fn request_status_name(code: u8) -> &'static str {
    match code {
        1 => "LES message store full",
        2 => "requested destination not served",
        3 => "satellite congestion",
        4 => "terrestrial congestion",
        5 => "requested service not provided",
        6 => "request in queue",
        7 => "request barred",
        8 => "MES not logged in",
        9 => "MES not commissioned",
        0x0A => "waiting for TDM assignment",
        0x0B => "illegal request",
        0x0C => "LES not in service",
        0x0D => "requested service temporarily unavailable",
        0x0E => "access to requested service denied",
        0x0F => "invalid service",
        0x10 => "invalid address",
        0x11 => "unable to decode: dictionary version not available",
        0x12 => "IWU number invalid",
        0x13 => "MES has not subscribed to this service",
        0x14 => "protocol version not supported",
        0x15 => "PSTN modem type not supported",
        0x16 => "unrecognised PDU type",
        _ => "unknown status",
    }
}

/// An LES Forced Clear's reason.
pub fn clear_reason_name(code: u8) -> &'static str {
    match code {
        1 => "LES timeout",
        2 => "MES protocol error",
        3 => "LES hardware error",
        4 => "operator forced clear",
        5 => "MES forced clear",
        6 => "LES protocol error",
        7 => "MES hardware error",
        8 => "MES timeout",
        9 => "unknown presentation code",
        0x0A => "unable to decode: dictionary version not available",
        0x0B => "IWU number invalid",
        0x0C => "MES has not subscribed to this service",
        0x0D => "requested service temporarily unavailable",
        0x0E => "access to requested service denied",
        0x0F => "invalid service",
        0x10 => "invalid address",
        0x11 => "destination MES not commissioned",
        0x12 => "destination MES not logged in",
        0x13 => "destination MES barred",
        0x14 => "requested service not provided",
        0x15 => "protocol version not supported",
        0x16 => "unrecognised PDU type",
        _ => "unknown reason",
    }
}

/// The Bulletin Board's channel type.
pub fn channel_type_name(code: u8) -> &'static str {
    match code {
        1 => "NCS",
        2 => "LES TDM",
        3 => "joint NCS and TDM",
        4 => "standby NCS",
        _ => "reserved",
    }
}

/// The fields of a packet, by type. A packet too short for its type's
/// fields, or of a type not read, is [`Fields::Unknown`].
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Fields {
    BulletinBoard {
        network_version: u8,
        frame_number: u16,
        signalling_channels: u8,
        frame_2_count: u8,
        empty_frame: bool,
        channel_type: u8,
        local_id: u8,
        station: Station,
        status: u8,
        #[serde(serialize_with = "ser_services")]
        services: u16,
        randomizing_interval: u8,
    },
    SignallingChannel {
        #[serde(serialize_with = "ser_services8")]
        services: u8,
        #[serde(serialize_with = "ser_up")]
        uplink: Channel,
        /// 28 slots, 2 bits each.
        slots: Vec<u8>,
    },
    AcknowledgementRequest {
        station: Station,
        logical_channel: u8,
        #[serde(serialize_with = "ser_up")]
        uplink: Channel,
        frame_offset: u8,
        slot: u8,
    },
    Announcement {
        mes: u32,
        station: Station,
        #[serde(serialize_with = "ser_down")]
        tdm: Channel,
        service: u8,
        direction: u8,
        priority: u8,
        /// The rest, for calls to the ship.
        logical_channel: Option<u8>,
        message_reference: Option<u32>,
        sub_address: Option<u8>,
        presentation: Option<u8>,
        packets: Option<u8>,
        last_count: Option<u8>,
    },
    Clear {
        mes: u32,
        station: Station,
        logical_channel: u8,
    },
    Assignment {
        mes: u32,
        station: Station,
        service: u8,
        direction: u8,
        /// For calls to the ship: the packets to come and the uplink for
        /// the acknowledgement.
        packets: Option<u8>,
        last_count: Option<u8>,
        #[serde(serialize_with = "ser_up_opt")]
        uplink: Option<Channel>,
        /// For calls from the ship: the channel and when to send.
        logical_channel: Option<u8>,
        frame_length: Option<u8>,
        duration: Option<u8>,
        #[serde(serialize_with = "ser_down_opt")]
        tdm: Option<Channel>,
        #[serde(serialize_with = "ser_up_opt")]
        message_channel: Option<Channel>,
        frame_offset: u8,
        slot: u8,
    },
    NetworkMonitor {
        subtype: u8,
        mes: u32,
        station: Station,
        logical_channel: u8,
        message_reference: u32,
        packets: u8,
        presentation: u8,
        last_count: u8,
    },
    Acknowledgement {
        station: Station,
        logical_channel: u8,
        frame_length: u8,
        duration: u8,
        #[serde(serialize_with = "ser_up")]
        message_channel: Channel,
        frame_offset: u8,
        slot: u8,
        errored_packets: Vec<u8>,
    },
    /// Distress Alert Acknowledgement, Distress Test Request, Logout
    /// Acknowledgement: a ship (and station).
    Mes {
        mes: u32,
        station: Option<Station>,
    },
    LoginAcknowledgement {
        mes: u32,
        #[serde(serialize_with = "ser_down")]
        ncs: Channel,
        network_version: Option<u8>,
        stations: Vec<ListedStation>,
    },
    ForcedClear {
        mes: u32,
        station: Station,
        logical_channel: u8,
        reason: u8,
    },
    /// Confirmation and Message Status.
    Confirmation {
        mes: u32,
        station: Station,
        message_reference: u32,
        delivered: bool,
        attempts: u8,
        /// The address (IA5, parity dropped); for a message not delivered,
        /// what is there (none seen yet).
        address: String,
    },
    MessageData {
        station: Station,
        logical_channel: u8,
        sequence: u8,
        /// The bytes between the header fields and the checksum.
        #[serde(serialize_with = "ser_hex")]
        data: Vec<u8>,
    },
    NetworkUpdate {
        network_version: u8,
        stations: Vec<ListedStation>,
    },
    RequestStatus {
        mes: u32,
        station: Station,
        rejected: bool,
        status: u8,
    },
    TestResult {
        mes: u32,
        station: Station,
        attempt: u8,
        bber_pass: bool,
        forward_attempts: u8,
        return_attempts: u8,
        distress_alert_test: u8,
        signal_strength: u8,
        overall: u8,
    },
    Egc {
        service: u8,
        continuation: bool,
        priority: u8,
        repetition: u8,
        message_sequence: u16,
        packet_sequence: u8,
        presentation: u8,
        /// Bytes 8 on, as long as SatDump's table gives for the service:
        /// live, 0x68, then the address (one byte for a NAVAREA/METAREA
        /// warning: 03 for METAREA III; four for a circular area), then
        /// two bytes that change with every packet (meaning unknown). The
        /// text starts after it.
        #[serde(serialize_with = "ser_hex")]
        address: Vec<u8>,
        #[serde(serialize_with = "ser_hex")]
        data: Vec<u8>,
    },
    Unknown,
}

impl Serialize for Station {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut m = s.serialize_struct("Station", 5)?;
        m.serialize_field("sat", &self.sat)?;
        m.serialize_field("les", &self.les)?;
        m.serialize_field("number", &self.number())?;
        m.serialize_field("region", region_name(self.sat))?;
        m.serialize_field("name", &self.name())?;
        m.end()
    }
}

/// A channel in a JSON record: `{"channel": 11802, "mhz": 1539.505}`, the
/// frequency on the downlink or the uplink as the field is.
fn ser_channel<S: serde::Serializer>(number: u16, mhz: f64, s: S) -> Result<S::Ok, S::Error> {
    use serde::ser::SerializeStruct;
    let mut m = s.serialize_struct("Channel", 2)?;
    m.serialize_field("channel", &number)?;
    // To the 2.5 kHz step: no float noise in the record.
    m.serialize_field("mhz", &((mhz * 4e3).round() / 4e3))?;
    m.end()
}

fn ser_down<S: serde::Serializer>(c: &Channel, s: S) -> Result<S::Ok, S::Error> {
    ser_channel(c.0, c.downlink_mhz(), s)
}

fn ser_up<S: serde::Serializer>(c: &Channel, s: S) -> Result<S::Ok, S::Error> {
    ser_channel(c.0, c.uplink_mhz(), s)
}

fn ser_down_opt<S: serde::Serializer>(c: &Option<Channel>, s: S) -> Result<S::Ok, S::Error> {
    match c {
        Some(c) => ser_down(c, s),
        None => s.serialize_none(),
    }
}

fn ser_up_opt<S: serde::Serializer>(c: &Option<Channel>, s: S) -> Result<S::Ok, S::Error> {
    match c {
        Some(c) => ser_up(c, s),
        None => s.serialize_none(),
    }
}

/// Service flags in a JSON record: the names of those set.
fn ser_services<S: serde::Serializer>(bits: &u16, s: S) -> Result<S::Ok, S::Error> {
    s.collect_seq(services(*bits))
}

/// The Signalling Channel's 8 flags: the first 8 of the 16.
fn ser_services8<S: serde::Serializer>(bits: &u8, s: S) -> Result<S::Ok, S::Error> {
    s.collect_seq(services(u16::from(*bits) << 8))
}

fn ser_hex<S: serde::Serializer>(b: &[u8], s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&hex(b))
}

/// Characters of text shown in a packet's line in words.
pub const PREVIEW_CHARS: usize = 60;

/// Bytes as text, when they read as IA5: bit 7 dropped (the EGC and
/// Message Data text seen live has odd parity there), and at least 90 %
/// of the bytes printable, CR, LF or tab. CR LF and a lone CR become a
/// line end; other control characters are dropped. None for bytes that do
/// not read as text (ITA2, binary), which the content classifier is for.
pub fn ia5_text(data: &[u8]) -> Option<String> {
    if data.is_empty() {
        return None;
    }
    let ok = data
        .iter()
        .filter(|&&x| {
            let c = x & 0x7F;
            (0x20..0x7F).contains(&c) || matches!(c, 9 | 10 | 13)
        })
        .count();
    if ok * 10 < data.len() * 9 {
        return None;
    }
    let mut t = String::with_capacity(data.len());
    let mut cr = false;
    for &x in data {
        let c = x & 0x7F;
        match c {
            13 => t.push('\n'),
            10 if cr => {}
            10 => t.push('\n'),
            9 | 0x20..=0x7E => t.push(char::from(c)),
            _ => {}
        }
        cr = c == 13;
    }
    Some(t)
}

/// The start of a packet's text ([`ia5_text`]) on one line: white space
/// run together, at most [`PREVIEW_CHARS`] characters.
pub fn preview(data: &[u8]) -> Option<String> {
    Some(preview_text(&ia5_text(data)?))
}

/// The start of a text on one line: white space run together, at most
/// [`PREVIEW_CHARS`] characters.
pub fn preview_text(text: &str) -> String {
    let mut t = String::new();
    for word in text.split_whitespace() {
        if !t.is_empty() {
            t.push(' ');
        }
        t.push_str(word);
        if t.chars().count() >= PREVIEW_CHARS {
            t = t.chars().take(PREVIEW_CHARS).collect();
            t.push('…');
            break;
        }
    }
    t
}

/// Bytes as IA5 (7 bits; bit 7 dropped), control characters as `.`.
fn ia5(b: &[u8]) -> String {
    b.iter()
        .map(|&x| {
            let c = x & 0x7F;
            if (0x20..0x7F).contains(&c) {
                char::from(c)
            } else {
                '.'
            }
        })
        .collect()
}

impl Fields {
    /// The fields of a packet of type `kind` (its whole bytes, header to
    /// checksum). Offsets count from the header's first byte.
    pub fn read(kind: u8, form: Form, p: &[u8]) -> Fields {
        // The offsets are written for the header each type usually comes
        // with (SatDump's): one byte for the Acknowledgement Request,
        // Clear, Network Monitor, Signalling Channel and Bulletin Board,
        // two for the rest. In another form the fields move with the
        // header: a long header's second length byte puts them one later;
        // a short one, as a short Announcement has (10 bytes, from the
        // ship, seen live), one earlier.
        let written = if matches!(kind, 0x00 | 0x02 | 0x05 | 0x06 | 0x07) {
            1
        } else {
            2
        };
        let actual = match form {
            Form::Short => 1,
            Form::Medium => 2,
            Form::Long => 3,
        };
        let shifted: Vec<u8>;
        let p: &[u8] = if actual > written {
            &p[(actual - written).min(p.len())..]
        } else if actual < written && !p.is_empty() {
            shifted = std::iter::once(p[0]).chain(p.iter().copied()).collect();
            &shifted
        } else {
            p
        };
        // The bytes before the checksum must hold the fields.
        let body = p.len().saturating_sub(2);
        let has = |n: usize| body >= n;
        let st = |i: usize| Station::from_byte(p[i]);
        match kind {
            0x07 if has(12) => Fields::BulletinBoard {
                network_version: p[1],
                frame_number: u16::from_be_bytes([p[2], p[3]]),
                signalling_channels: p[4] >> 2,
                frame_2_count: (p[5] >> 4) * 2,
                empty_frame: p[5] & 0x08 != 0,
                channel_type: p[6] >> 5,
                local_id: (p[6] >> 2) & 0x07,
                station: st(7),
                status: p[8],
                services: u16::from_be_bytes([p[9], p[10]]),
                randomizing_interval: p[11],
            },
            0x06 if has(11) => Fields::SignallingChannel {
                services: p[1],
                uplink: Channel::at(p, 2),
                slots: p[4..11]
                    .iter()
                    .flat_map(|&b| [b >> 6, (b >> 4) & 3, (b >> 2) & 3, b & 3])
                    .collect(),
            },
            0x00 if has(7) => Fields::AcknowledgementRequest {
                station: st(1),
                logical_channel: p[2],
                uplink: Channel::at(p, 3),
                frame_offset: p[5],
                slot: p[6] & 0x1F,
            },
            0x01 if has(9) => {
                let to_ship = (p[8] >> 2) & 3 == 0 && has(17);
                Fields::Announcement {
                    mes: mes(p, 2),
                    station: st(5),
                    tdm: Channel::at(p, 6),
                    service: p[8] >> 4,
                    direction: (p[8] >> 2) & 3,
                    priority: p[8] & 3,
                    logical_channel: to_ship.then(|| p[9]),
                    message_reference: to_ship.then(|| mes(p, 10)),
                    sub_address: to_ship.then(|| p[13]),
                    presentation: to_ship.then(|| p[14]),
                    packets: to_ship.then(|| p[15]),
                    last_count: to_ship.then(|| p[16]),
                }
            }
            // A short Clear: the ship from byte 1.
            0x02 if has(6) => Fields::Clear {
                mes: mes(p, 1),
                station: st(4),
                logical_channel: p[5],
            },
            0x03 if has(7) => {
                let direction = (p[6] >> 2) & 3;
                let service = p[6] >> 4;
                // The slot is the low bits of the byte whose top bit is
                // a.m./p.m. (SatDump reads the next byte, which in the
                // recordings' Assignments is the checksum).
                if direction == 0 && has(13) {
                    Fields::Assignment {
                        mes: mes(p, 2),
                        station: st(5),
                        service,
                        direction,
                        packets: Some(p[7]),
                        last_count: Some(p[8]),
                        uplink: Some(Channel::at(p, 9)),
                        logical_channel: None,
                        frame_length: None,
                        duration: None,
                        tdm: None,
                        message_channel: None,
                        frame_offset: p[11],
                        slot: p[12] & 0x1F,
                    }
                } else if direction != 0 && has(16) {
                    Fields::Assignment {
                        mes: mes(p, 2),
                        station: st(5),
                        service,
                        direction,
                        packets: None,
                        last_count: None,
                        uplink: None,
                        logical_channel: Some(p[7]),
                        frame_length: Some(p[8]),
                        duration: Some(p[9]),
                        tdm: Some(Channel::at(p, 10)),
                        message_channel: Some(Channel::at(p, 12)),
                        frame_offset: p[14],
                        slot: p[15] & 0x1F,
                    }
                } else {
                    Fields::Unknown
                }
            }
            // Only the short form: a medium one (`85 25 10 <LES> …`, live on
            // every TDM) has another layout, its byte 3 the TDM's own
            // station, then counters; shown in hex until it is known.
            0x05 if form == Form::Short && has(13) => Fields::NetworkMonitor {
                subtype: p[1] >> 4,
                mes: mes(p, 2),
                station: st(5),
                logical_channel: p[6],
                message_reference: mes(p, 7),
                packets: p[10],
                presentation: p[11],
                last_count: p[12],
            },
            0x10 if has(10) => Fields::Acknowledgement {
                station: st(2),
                logical_channel: p[3],
                frame_length: p[4],
                duration: p[5],
                message_channel: Channel::at(p, 6),
                frame_offset: p[8],
                slot: p[9] & 0x1F,
                errored_packets: p[10..body].to_vec(),
            },
            0x11 | 0x20 if has(6) => Fields::Mes {
                mes: mes(p, 2),
                station: Some(st(5)),
            },
            0x13 if has(5) => Fields::Mes {
                mes: mes(p, 2),
                station: None,
            },
            0x12 if has(7) => Fields::LoginAcknowledgement {
                mes: mes(p, 2),
                ncs: Channel::at(p, 5),
                network_version: has(8).then(|| p[7]),
                stations: if has(9) {
                    stations(p, 9, usize::from(p[8]))
                } else {
                    Vec::new()
                },
            },
            0x19 if has(8) => Fields::ForcedClear {
                mes: mes(p, 2),
                station: st(5),
                logical_channel: p[6],
                reason: p[7],
            },
            0x28 | 0x29 if has(11) => {
                // Byte 9 counts itself, the status byte and the address
                // after them. SatDump takes the address's first three
                // characters for a non-delivery code: live, a delivered
                // message's "xx@example.test" came out as code "xx@" and
                // address "example.test".
                let end = (9 + usize::from(p[9])).clamp(11, body);
                Fields::Confirmation {
                    mes: mes(p, 2),
                    station: st(5),
                    message_reference: mes(p, 6),
                    delivered: p[10] & 0x80 != 0,
                    attempts: p[10] & 0x7F,
                    address: ia5(&p[11..end]),
                }
            }
            0x2A if has(5) => Fields::MessageData {
                station: st(2),
                logical_channel: p[3],
                sequence: p[4],
                data: p[5..body].to_vec(),
            },
            0x2B if has(4) => Fields::NetworkUpdate {
                network_version: p[2],
                stations: stations(p, 4, usize::from(p[3])),
            },
            0x2C if has(7) => Fields::RequestStatus {
                mes: mes(p, 2),
                station: st(5),
                rejected: p[6] & 0x80 != 0,
                status: p[6] & 0x7F,
            },
            0x2D if has(9) => Fields::TestResult {
                mes: mes(p, 2),
                station: st(5),
                attempt: p[6] >> 6,
                bber_pass: (p[6] >> 4) & 3 == 1,
                forward_attempts: (p[6] >> 2) & 3,
                return_attempts: p[6] & 3,
                distress_alert_test: p[7] >> 4,
                signal_strength: p[7] & 0x0F,
                overall: p[8] >> 4,
            },
            0x30..=0x32 if has(8) => {
                let a = egc_address_len(p[2]);
                let (address, data) = if has(8 + a) {
                    (p[8..8 + a].to_vec(), p[8 + a..body].to_vec())
                } else {
                    (p[8..body].to_vec(), Vec::new())
                };
                Fields::Egc {
                    service: p[2],
                    continuation: p[3] & 0x80 != 0,
                    priority: (p[3] >> 5) & 3,
                    repetition: p[3] & 0x1F,
                    message_sequence: u16::from_be_bytes([p[4], p[5]]),
                    packet_sequence: p[6],
                    presentation: p[7],
                    address,
                    data,
                }
            }
            _ => Fields::Unknown,
        }
    }

    /// The fields in words (without the type's name).
    pub fn describe(&self) -> String {
        let mhz = |c: Channel| format!("{:.3} MHz", c.downlink_mhz());
        let up = |c: Channel| format!("uplink {:.3} MHz", c.uplink_mhz());
        match self {
            Fields::BulletinBoard {
                network_version,
                frame_number,
                signalling_channels,
                channel_type,
                station,
                status,
                ..
            } => {
                let mut flags = Vec::new();
                if status & 0x20 != 0 {
                    flags.push("in service");
                }
                if status & 0x10 != 0 {
                    flags.push("clear");
                }
                if status & 0x08 != 0 {
                    flags.push("links open");
                }
                format!(
                    "{} {} · {} · frame {frame_number} · {signalling_channels} signalling channels · return links {} bit/s · network version {network_version}{}",
                    channel_type_name(*channel_type),
                    station.label(),
                    region_name(station.sat),
                    if status & 0x80 != 0 { 600 } else { 300 },
                    if flags.is_empty() {
                        String::new()
                    } else {
                        format!(" · {}", flags.join(", "))
                    }
                )
            }
            Fields::SignallingChannel { uplink, slots, .. } => {
                let busy = slots.iter().filter(|&&s| s != 0).count();
                format!("{} · {busy} of 28 slots marked", up(*uplink))
            }
            Fields::AcknowledgementRequest {
                station,
                logical_channel,
                uplink,
                frame_offset,
                slot,
            } => format!(
                "LES {} · channel {logical_channel} · {} · frame offset {frame_offset}, slot {slot}",
                station.number(),
                up(*uplink)
            ),
            Fields::Announcement {
                mes,
                station,
                tdm,
                service,
                direction,
                priority,
                logical_channel,
                message_reference,
                presentation,
                packets,
                ..
            } => {
                let mut s = format!(
                    "MES {mes} · LES {} on {} · {} · {} · {}",
                    station.number(),
                    mhz(*tdm),
                    service_name(*service),
                    direction_name(*direction),
                    match priority {
                        0 => "routine",
                        3 => "distress",
                        _ => "priority ?",
                    }
                );
                if let (Some(c), Some(r), Some(pr), Some(n)) =
                    (logical_channel, message_reference, presentation, packets)
                {
                    s.push_str(&format!(
                        " · channel {c} · message {r} · presentation {pr} · {n} packets"
                    ));
                }
                s
            }
            Fields::Clear {
                mes,
                station,
                logical_channel,
            } => format!(
                "MES {mes} · LES {} · channel {logical_channel}",
                station.number()
            ),
            Fields::Assignment {
                mes,
                station,
                service,
                direction,
                packets,
                uplink,
                logical_channel,
                tdm,
                message_channel,
                ..
            } => {
                let mut s = format!(
                    "MES {mes} · LES {} · {} · {}",
                    station.number(),
                    service_name(*service),
                    direction_name(*direction)
                );
                if let Some(n) = packets {
                    s.push_str(&format!(" · {n} packets"));
                }
                if let Some(u) = uplink {
                    s.push_str(&format!(" · acknowledge on {}", up(*u)));
                }
                if let (Some(c), Some(t), Some(m)) = (logical_channel, tdm, message_channel) {
                    s.push_str(&format!(
                        " · channel {c} · TDM {} · send on {}",
                        mhz(*t),
                        up(*m)
                    ));
                }
                s
            }
            Fields::NetworkMonitor {
                mes,
                station,
                logical_channel,
                message_reference,
                packets,
                presentation,
                ..
            } => format!(
                "MES {mes} · LES {} · channel {logical_channel} · message {message_reference} · presentation {presentation} · {packets} packets",
                station.number()
            ),
            Fields::Acknowledgement {
                station,
                logical_channel,
                errored_packets,
                ..
            } => format!(
                "LES {} · channel {logical_channel} · {}",
                station.number(),
                if errored_packets.is_empty() {
                    "all packets received".to_string()
                } else {
                    format!("packets to send again: {errored_packets:?}")
                }
            ),
            Fields::Mes { mes, station } => match station {
                Some(s) => format!("MES {mes} · LES {}", s.number()),
                None => format!("MES {mes}"),
            },
            Fields::LoginAcknowledgement {
                mes,
                ncs,
                network_version,
                stations,
            } => {
                let mut s = format!("MES {mes} · NCS {}", mhz(*ncs));
                if let Some(v) = network_version {
                    s.push_str(&format!(" · network version {v}"));
                }
                if !stations.is_empty() {
                    s.push_str(&format!(" · {}", list(stations)));
                }
                s
            }
            Fields::ForcedClear {
                mes,
                station,
                logical_channel,
                reason,
            } => format!(
                "MES {mes} · LES {} · channel {logical_channel} · {}",
                station.number(),
                clear_reason_name(*reason)
            ),
            Fields::Confirmation {
                mes,
                station,
                message_reference,
                delivered,
                attempts,
                address,
            } => {
                let mut s = format!(
                    "MES {mes} · LES {} · message {message_reference} · {} · {attempts} attempt(s)",
                    station.number(),
                    if *delivered {
                        "delivered"
                    } else {
                        "not delivered"
                    }
                );
                if !address.is_empty() {
                    s.push_str(&format!(" · to {address:?}"));
                }
                s
            }
            Fields::MessageData {
                station,
                logical_channel,
                sequence,
                data,
            } => format!(
                "LES {} · channel {logical_channel} · packet {sequence} · {} bytes{}",
                station.number(),
                data.len(),
                preview(data).map_or(String::new(), |t| format!(": {t:?}"))
            ),
            Fields::NetworkUpdate {
                network_version,
                stations,
            } => format!("network version {network_version} · {}", list(stations)),
            Fields::RequestStatus {
                mes,
                station,
                rejected,
                status,
            } => format!(
                "MES {mes} · LES {} · {} · {}",
                station.number(),
                if *rejected { "rejected" } else { "pending" },
                request_status_name(*status)
            ),
            Fields::TestResult {
                mes,
                station,
                bber_pass,
                distress_alert_test,
                overall,
                ..
            } => format!(
                "MES {mes} · LES {} · bulletin board error rate {} · distress alert test {} · {}",
                station.number(),
                if *bber_pass { "pass" } else { "fail" },
                match distress_alert_test {
                    0 => "no response",
                    1 => "not applicable",
                    2 => "OK",
                    3 => "nature of distress not default",
                    4 => "null data",
                    5 => "incorrect protocol",
                    6 => "invalid data format",
                    7 => "automatically activated",
                    _ => "?",
                },
                match overall {
                    0..=3 => "all applicable tests pass",
                    4 => "forward message transfer fail",
                    5 => "return message transfer fail",
                    6 => "signal unreadable",
                    7 => "signal level excessive",
                    8 => "distress alert test fail",
                    9 => "unspecified fail",
                    _ => "result ?",
                }
            ),
            Fields::Egc {
                service,
                continuation,
                priority,
                repetition,
                message_sequence,
                packet_sequence,
                presentation,
                address,
                data,
            } => {
                // The NAVAREA or METAREA, for the services sent to one.
                let area = match (service, address.get(1)) {
                    (0x31, Some(n)) => format!(" · area {n}"),
                    _ => String::new(),
                };
                format!(
                    "{} · {} · message {message_sequence} packet {packet_sequence}{} · repetition {repetition} · presentation {presentation}{area} · address block {} · {} bytes{}",
                    egc_service_name(*service),
                    priority_name(*priority),
                    if *continuation { " (continued)" } else { "" },
                    hex(address),
                    data.len(),
                    preview(data).map_or(String::new(), |t| format!(": {t:?}"))
                )
            }
            Fields::Unknown => String::new(),
        }
    }
}

/// A station list, short: "8 stations: 101 on 1539.665, …".
fn list(stations: &[ListedStation]) -> String {
    let each: Vec<String> = stations
        .iter()
        .map(|s| match s.tdm {
            Some(c) => format!("{} on {:.3}", s.station.number(), c.downlink_mhz()),
            None => s.station.number().to_string(),
        })
        .collect();
    format!("{} stations: {}", stations.len(), each.join(", "))
}

/// The packets of whole frames, put together across frames: multiframe
/// packets reassembled, and counts kept.
#[derive(Debug, Default)]
pub struct Packets {
    multi: Multiframe,
    pub good: u64,
    pub unsent: u64,
    pub bad: u64,
    /// Frames whose packets ended at a header that could not be read.
    pub bad_ends: u64,
}

impl Packets {
    pub fn new() -> Self {
        Self::default()
    }

    /// Large packets given up while putting them together.
    pub fn multiframe_lost(&self) -> u64 {
        self.multi.lost
    }

    /// The packets of a frame (multiframe pieces replaced by the packet
    /// they complete, when they do).
    pub fn frame(&mut self, bytes: &[u8; FRAME_BYTES]) -> Vec<Packet> {
        let (ps, end) = split(bytes);
        if matches!(end, End::BadHeader(_)) {
            self.bad_ends += 1;
        }
        let mut out = Vec::with_capacity(ps.len());
        for p in ps {
            match p.check {
                Check::Good => self.good += 1,
                Check::Unsent => self.unsent += 1,
                Check::Bad => self.bad += 1,
            }
            if let Some(p) = self.multi.push(p) {
                out.push(p);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from_hex(s: &str) -> Vec<u8> {
        s.split_whitespace()
            .map(|h| u8::from_str_radix(h, 16).unwrap())
            .collect()
    }

    /// A packet with its checksum filled in.
    fn sealed(mut p: Vec<u8>) -> Vec<u8> {
        let c = checksum(&p).to_be_bytes();
        let n = p.len();
        p[n - 2] = c[0];
        p[n - 1] = c[1];
        p
    }

    // Packets from the recordings of 2026-11-11 and -13, checksums good.
    const BB_LES112: &str = "7d 00 1a 49 18 e0 40 4c f0 ff 79 08 28 04";
    const SC_LES112: &str = "6c 12 2e 1c 00 00 00 00 00 00 00 62 d6";
    const LOGIN_SHORT: &str = "92 07 0f 42 41 31 24 bc c4";
    const NETWORK_UPDATE: &str = "ab 34 97 08 41 ff ff ff 2e 5a 42 ff ff ff 2e 46 43 ff ff ff 2e 4e 44 ff ff ff 2e 3e 45 ff ff ff ff ff 4c ff ff ff 2e 1a 55 ff ff ff 2e 5e 72 ff ff ff 2e 42 39 d9";
    const ASSIGNMENT: &str = "83 10 0f 42 42 42 e4 86 01 01 2e 46 2e 5a a6 83 19 ee";
    const CLEAR_SHORT: &str = "27 0f 42 43 4c bc e3 5a";
    const NETWORK_MONITOR: &str = "5e 00 0f 42 44 44 77 03 0d 44 01 07 14 96 4c";
    const TEST_RESULT: &str = "ad 0d 0f 42 45 42 55 21 00 2e 62 a7 86 55 e6";

    #[test]
    fn checksums_of_real_packets() {
        for s in [
            BB_LES112,
            SC_LES112,
            LOGIN_SHORT,
            NETWORK_UPDATE,
            ASSIGNMENT,
            CLEAR_SHORT,
            NETWORK_MONITOR,
            TEST_RESULT,
        ] {
            let p = from_hex(s);
            let h = header(&p).unwrap();
            assert_eq!(h.len, p.len(), "{s}");
            let sent = u16::from_be_bytes([p[p.len() - 2], p[p.len() - 1]]);
            assert_eq!(checksum(&p), sent, "{s}");
        }
    }

    #[test]
    fn headers_of_each_form() {
        assert_eq!(
            header(&[0x7D]).unwrap(),
            Header {
                kind: 7,
                form: Form::Short,
                len: 14
            }
        );
        assert_eq!(
            header(&[0xAB, 0x34]).unwrap(),
            Header {
                kind: 0x2B,
                form: Form::Medium,
                len: 0x36
            }
        );
        assert_eq!(
            header(&[0xEA, 0x01, 0x02]).unwrap(),
            Header {
                kind: 0x2A,
                form: Form::Long,
                len: 0x105
            }
        );
        assert_eq!(header(&[0xEA, 0x01]), None);
    }

    #[test]
    fn bulletin_board_of_les_112() {
        let p = from_hex(BB_LES112);
        let Fields::BulletinBoard {
            frame_number,
            signalling_channels,
            channel_type,
            station,
            randomizing_interval,
            ..
        } = Fields::read(7, Form::Short, &p)
        else {
            panic!("not read");
        };
        assert_eq!(frame_number, 6729);
        assert_eq!(signalling_channels, 6);
        assert_eq!(channel_type_name(channel_type), "LES TDM");
        assert_eq!(station.number(), 112);
        assert_eq!(region_name(station.sat), "AOR-E");
        assert_eq!(station.name(), Some("Stratos Global (Burum), Netherlands"));
        assert_eq!(randomizing_interval, 8);
    }

    #[test]
    fn downlink_channels_are_where_the_carriers_are() {
        // The NCS's channel in a Login Acknowledgement: AOR-E's NCS.
        let Fields::LoginAcknowledgement {
            mes,
            ncs,
            network_version,
            stations,
        } = Fields::read(0x12, Form::Medium, &from_hex(LOGIN_SHORT))
        else {
            panic!("not read");
        };
        assert_eq!(mes, 1000001);
        assert!((ncs.downlink_mhz() - 1541.450).abs() < 1e-9);
        assert_eq!(network_version, None, "a short one ends before it");
        assert!(stations.is_empty());

        // The Network Update's stations, on the TDMs they are received on.
        let Fields::NetworkUpdate {
            network_version,
            stations,
        } = Fields::read(0x2B, Form::Medium, &from_hex(NETWORK_UPDATE))
        else {
            panic!("not read");
        };
        assert_eq!(network_version, 151);
        let at: Vec<(u16, Option<String>)> = stations
            .iter()
            .map(|s| {
                (
                    s.station.number(),
                    s.tdm.map(|c| format!("{:.3}", c.downlink_mhz())),
                )
            })
            .collect();
        let f = |n, m: &str| (n, Some(m.to_string()));
        assert_eq!(
            at,
            vec![
                f(101, "1539.665"),
                f(102, "1539.615"),
                f(103, "1539.635"),
                f(104, "1539.595"),
                (105, None),
                f(112, "1539.505"),
                f(121, "1539.675"),
                f(150, "1539.605"),
            ]
        );
    }

    #[test]
    fn other_types_read() {
        let Fields::Assignment {
            mes,
            station,
            service,
            direction,
            logical_channel,
            tdm,
            ..
        } = Fields::read(3, Form::Medium, &from_hex(ASSIGNMENT))
        else {
            panic!("not read");
        };
        assert_eq!((mes, station.number()), (1000002, 102));
        assert_eq!(service_name(service), "message performance verification");
        assert_eq!(direction_name(direction), "from the ship");
        assert_eq!(logical_channel, Some(0x86));
        assert_eq!(format!("{:.3}", tdm.unwrap().downlink_mhz()), "1539.615");

        assert_eq!(
            Fields::read(2, Form::Short, &from_hex(CLEAR_SHORT)),
            Fields::Clear {
                mes: 1000003,
                station: Station { sat: 1, les: 12 },
                logical_channel: 0xBC
            }
        );
        let Fields::NetworkMonitor {
            station,
            packets,
            presentation,
            ..
        } = Fields::read(5, Form::Short, &from_hex(NETWORK_MONITOR))
        else {
            panic!("not read");
        };
        assert_eq!((station.number(), packets, presentation), (104, 1, 7));
        let Fields::TestResult {
            station,
            bber_pass,
            distress_alert_test,
            overall,
            ..
        } = Fields::read(0x2D, Form::Medium, &from_hex(TEST_RESULT))
        else {
            panic!("not read");
        };
        assert_eq!(station.number(), 102);
        assert!(bber_pass);
        assert_eq!((distress_alert_test, overall), (2, 0));
    }

    // From a live capture of the AOR-E NCS, 2026-12-05 ~01:40 UTC. Here and
    // above, the ships' numbers, the message references and the address
    // are masked, the checksums made again.
    const ANNOUNCEMENT: &str = "81 11 0F 42 46 55 2E 5E E0 8D 00 00 00 00 07 01 40 54 ED";
    const ANNOUNCEMENT_SHORT: &str = "19 0F 42 47 45 2E 1E 04 BC FE";
    const CONFIRMATION: &str =
        "A8 1A 0F 42 48 4C 03 0D 48 11 81 F8 F8 40 E5 F8 61 6D 70 EC E5 AE F4 E5 73 F4 29 3C";
    const CONFIRMATION_EMPTY: &str = "A8 0B 0F 42 49 55 03 0D 49 02 81 A5 DD";
    const EGC_1: &str =
        "B1 1C 31 A1 67 F9 01 00 68 03 A2 F3 C7 C1 4C 45 20 57 C1 52 CE 49 CE C7 20 4F CE 20 F4 60";

    fn packet(s: &str) -> Packet {
        let p = from_hex(s);
        let h = header(&p).unwrap();
        assert_eq!(h.len, p.len(), "{s}");
        Packet::new(0, h, &p)
    }

    #[test]
    fn tdm_packets_seen_live() {
        // A medium Network Monitor is not the short one's layout.
        let nm = packet(
            "85 25 10 4C 00 00 00 00 00 00 00 00 00 00 01 F2 00 00 52 00 00 26 00 00 05 00 00 03 \
             00 00 00 00 00 00 01 00 0A 02 7A",
        );
        assert_eq!(nm.check, Check::Good);
        assert_eq!(nm.fields(), Fields::Unknown);
        // Message Data with IA5 text (odd parity in bit 7).
        let m = packet(
            "AA 69 55 90 01 C1 D3 C7 20 32 31 20 4C 45 D3 20 B0 B0 B0 B0 B0 B0 B0 B0 B0 20 20 B5 AD \
             C4 45 43 AD 32 B0 32 B6 20 B0 31 BA B3 37 BA 31 B6 20 32 B0 B0 B0 B0 B9 54 C8 49 D3 20 \
             49 D3 20 C1 20 54 45 D3 54 20 CD D3 C7 20 46 52 4F CD 20 D3 54 C1 54 49 4F CE 20 CE 4F \
             AE 31 20 54 4F 20 D3 54 C1 54 49 4F CE 20 CE 4F AE 32 DD F2",
        );
        assert_eq!(m.check, Check::Good);
        assert_eq!(
            m.describe(),
            "Message Data · LES 121 · channel 144 · packet 1 · 100 bytes: \
             \"ASG 21 LES 000000000 5-DEC-2026 01:37:16 200009THIS IS A TES…\""
        );
        // An Acknowledgement: errored packets from byte 10.
        let Fields::Acknowledgement {
            station,
            logical_channel,
            errored_packets,
            slot,
            ..
        } = packet("90 0B 4C F6 01 01 2E 1E AC 03 02 B3 71").fields()
        else {
            panic!("not read");
        };
        assert_eq!((station.number(), logical_channel, slot), (112, 0xF6, 3));
        assert_eq!(errored_packets, [2]);
        // An Acknowledgement Request (short), after a message on channel 141.
        let Fields::AcknowledgementRequest {
            station,
            logical_channel,
            ..
        } = packet("08 55 8D 2E 52 9D 06 0E E5").fields()
        else {
            panic!("not read");
        };
        assert_eq!((station.number(), logical_channel), (121, 141));
    }

    #[test]
    fn ncs_packets_seen_live() {
        let a = packet(ANNOUNCEMENT);
        assert_eq!(a.check, Check::Good);
        assert_eq!(
            a.describe(),
            "Announcement · MES 1000006 · LES 121 on 1539.675 MHz · message performance verification · \
             to the ship · routine · channel 141 · message 0 · presentation 7 · 1 packets"
        );
        // A short Announcement: the fields one byte earlier.
        let a = packet(ANNOUNCEMENT_SHORT);
        assert_eq!(a.check, Check::Good);
        let Fields::Announcement {
            mes,
            station,
            tdm,
            direction,
            presentation,
            ..
        } = a.fields()
        else {
            panic!("not read");
        };
        assert_eq!((mes, station.number()), (1000007, 105));
        assert_eq!(format!("{:.3}", tdm.downlink_mhz()), "1539.515");
        assert_eq!(direction_name(direction), "from the ship");
        assert_eq!(presentation, None);

        // The address is all of it: "xx@" is not a non-delivery code.
        let c = packet(CONFIRMATION);
        assert_eq!(c.check, Check::Good);
        let Fields::Confirmation {
            message_reference,
            delivered,
            attempts,
            address,
            ..
        } = c.fields()
        else {
            panic!("not read");
        };
        assert_eq!((message_reference, delivered, attempts), (200008, true, 1));
        assert_eq!(address, "xx@example.test");
        let Fields::Confirmation { address, .. } = packet(CONFIRMATION_EMPTY).fields() else {
            panic!("not read");
        };
        assert_eq!(address, "");

        let e = packet(EGC_1);
        assert_eq!(e.check, Check::Good);
        let Fields::Egc {
            service,
            continuation,
            priority,
            message_sequence,
            packet_sequence,
            address,
            data,
            ..
        } = e.fields()
        else {
            panic!("not read");
        };
        assert_eq!((service, continuation, priority), (0x31, true, 1));
        assert_eq!((message_sequence, packet_sequence), (26617, 1));
        assert_eq!(address, [0x68, 0x03, 0xA2, 0xF3]);
        assert_eq!(preview(&data).as_deref(), Some("GALE WARNING ON"));
        assert!(e.describe().contains("· area 3 ·"), "{}", e.describe());
    }

    #[test]
    fn a_bad_packet_does_not_end_the_frame() {
        let mut frame = [0u8; FRAME_BYTES];
        let bb = from_hex(BB_LES112);
        let mut sc = from_hex(SC_LES112);
        sc[4] ^= 0x40; // a wrong byte: the checksum fails
        let login = from_hex(LOGIN_SHORT);
        let mut i = 0;
        for p in [&bb, &sc, &login] {
            frame[i..i + p.len()].copy_from_slice(p);
            i += p.len();
        }
        let (ps, end) = split(&frame);
        assert_eq!(end, End::Marker(i));
        let checks: Vec<(u8, Check)> = ps.iter().map(|p| (p.kind, p.check)).collect();
        assert_eq!(
            checks,
            vec![(7, Check::Good), (6, Check::Bad), (0x12, Check::Good)]
        );
        assert!(ps[1].describe().ends_with("BAD CHECKSUM"));

        // A packet with no checksum: taken as sent so after good packets,
        // as bad after a bad one (where it begins rests on the bad one's
        // length) or first in the frame.
        let unsent = [0x25, 0xCC, 0x03, 0x00, 0x00, 0x00];
        for (after, want) in [(&bb, Check::Unsent), (&sc, Check::Bad)] {
            let mut frame = [0u8; FRAME_BYTES];
            frame[..bb.len()].copy_from_slice(&bb);
            let mut i = bb.len();
            if after == &sc {
                frame[i..i + sc.len()].copy_from_slice(&sc);
                i += sc.len();
            }
            frame[i..i + unsent.len()].copy_from_slice(&unsent);
            let (ps, _) = split(&frame);
            assert_eq!(ps.last().unwrap().check, want);
        }
        let mut frame = [0u8; FRAME_BYTES];
        frame[..unsent.len()].copy_from_slice(&unsent);
        assert_eq!(split(&frame).0[0].check, Check::Bad, "first in the frame");

        // A header whose length runs past the frame ends it.
        let mut frame = [0u8; FRAME_BYTES];
        frame[..bb.len()].copy_from_slice(&bb);
        frame[bb.len()] = 0xEA;
        frame[bb.len() + 1] = 0x10;
        let (ps, end) = split(&frame);
        assert_eq!(ps.len(), 1);
        assert_eq!(end, End::BadHeader(bb.len()));
    }

    #[test]
    fn multiframe_packets_are_put_back_together() {
        // A Message Data packet of 700 bytes (long header), in three
        // pieces.
        let mut big = vec![0xEA, 0x02, 0xB9, 0x4C, 0x21, 0x01];
        big.extend((0..692).map(|i| (i % 251) as u8));
        big.extend([0, 0]);
        let big = sealed(big);
        assert_eq!(header(&big).unwrap().len, 700);
        let pieces: Vec<Packet> = big
            .chunks(250)
            .enumerate()
            .map(|(k, c)| {
                let kind = if k == 0 { 0x3D } else { 0x3E };
                let mut p = vec![0x80 | kind, (c.len() + 2) as u8];
                p.extend_from_slice(c);
                p.extend([0, 0]);
                let p = sealed(p);
                Packet::new(10 * k, header(&p).unwrap(), &p)
            })
            .collect();
        let mut m = Multiframe::new();
        let out: Vec<Packet> = pieces.into_iter().filter_map(|p| m.push(p)).collect();
        assert_eq!(out.len(), 1);
        let p = &out[0];
        assert!(p.reassembled);
        assert_eq!((p.kind, p.check, p.offset), (0x2A, Check::Good, 0));
        assert_eq!(p.bytes, big);
        let Fields::MessageData {
            station,
            logical_channel,
            sequence,
            data,
        } = p.fields()
        else {
            panic!("not read");
        };
        assert_eq!(
            (station.number(), logical_channel, sequence),
            (112, 0x21, 1)
        );
        assert_eq!(data.len(), 692, "to the checksum, last byte included");

        // As on the air (NCS 144, 2026-12-05): an EGC packet of 254 bytes
        // in two pieces, its own checksum not sent.
        let start = from_hex("BD 0C B2 FC 31 A1 68 38 04 00 68 0F 06 96");
        let mut cont = vec![0xBE, 0xF4];
        cont.extend((0..242).map(|i| 0x41 + (i % 26) as u8));
        cont.extend([0, 0]);
        let cont = sealed(cont);
        assert_eq!(
            start[12..],
            checksum(&start).to_be_bytes(),
            "the start piece as sent"
        );
        let mut m = Multiframe::new();
        assert_eq!(
            m.push(Packet::new(625, header(&start).unwrap(), &start)),
            None
        );
        let p = m
            .push(Packet::new(27, header(&cont).unwrap(), &cont))
            .expect("whole at 252 bytes of 254");
        assert!(p.reassembled);
        assert_eq!(
            (p.kind, p.bytes.len(), p.check, p.offset),
            (0x32, 254, Check::Good, 625)
        );
        assert_eq!(p.bytes[252..], [0, 0]);
        assert_eq!(m.lost, 0);

        // A continuation with no start is dropped and counted.
        let lone = sealed(vec![0xBE, 4, 1, 2, 0, 0]);
        assert_eq!(m.push(Packet::new(0, header(&lone).unwrap(), &lone)), None);
        assert_eq!(m.lost, 1);
    }

    #[test]
    fn every_type_described_in_words() {
        let p = from_hex(NETWORK_UPDATE);
        let pk = Packet::new(0, header(&p).unwrap(), &p);
        assert_eq!(
            pk.describe(),
            "Network Update · network version 151 · 8 stations: 101 on 1539.665, 102 on 1539.615, \
             103 on 1539.635, 104 on 1539.595, 105, 112 on 1539.505, 121 on 1539.675, 150 on 1539.605"
        );
        let p = from_hex(BB_LES112);
        assert_eq!(
            Packet::new(0, header(&p).unwrap(), &p).describe(),
            "Bulletin Board · LES TDM 112 Stratos Global (Burum), Netherlands · AOR-E · frame 6729 · \
             6 signalling channels · return links 600 bit/s · network version 0 · in service, clear"
        );
        // A type not read: its bytes.
        let p = sealed(vec![
            0xA3, 0x0C, 0xC7, 0xC7, 0x01, 0x55, 0x01, 0x04, 0x77, 0x40, 0x80, 0x54, 0, 0,
        ]);
        let d = Packet::new(0, header(&p).unwrap(), &p).describe();
        assert!(d.starts_with("Individual Poll · 14 bytes: A3 0C C7"), "{d}");
    }
}
