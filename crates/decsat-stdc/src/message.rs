//! Messages: Message Data put back together per station and logical
//! channel, matched to the Announcement that gave its packet count, and
//! EGC broadcasts put back together per message number. See
//! `docs/DESIGN.md` §3f, *Messages*.
//!
//! Checked on a live capture of the NCS and nine LES TDMs (2026-12-05):
//!
//! - A message's packets come on the LES's TDM 5 or 6 frames after the
//!   NCS's Announcement for the same station and logical channel. The
//!   Announcement gives the packet count and the bytes in the last packet
//!   (its "last count": 64 for the 64-byte test messages, 100 and 20 for
//!   the others), so a message is known whole when they are in. Without one
//!   it closes after [`MESSAGE_TIMEOUT_FRAMES`] without a packet (SatDump
//!   closes every message so, after 30 s, keyed by channel alone).
//! - An EGC message's packets carry a continuation flag, clear on the last
//!   one. A double-header message has two parts a packet, part 1 (0x31)
//!   before part 2 (0x32) in the text. A message sent again (EGC repeats
//!   them) is dropped once it has come whole.
//!
//! Packets with a bad checksum are left out (the gap is reported); a packet
//! sent twice is kept once and counted.

use std::collections::{BTreeMap, VecDeque};

use serde::Serialize;

use crate::content::{self, Classifier, Content, Hints};
use crate::frame::FRAMES_PER_DAY;
use crate::packet::{self, Check, Fields, Packet, Station};

/// A message on a logical channel closes after this many frames (8.64 s
/// each) without a packet, when no Announcement says how many to expect.
pub const MESSAGE_TIMEOUT_FRAMES: f64 = 6.0;
/// An EGC message closes after this many frames without a packet.
pub const EGC_TIMEOUT_FRAMES: f64 = 6.0;
/// An Announcement belongs to a message whose first packet comes at most
/// this many frames after it (5 or 6 seen live).
pub const ANNOUNCED_WITHIN_FRAMES: u32 = 30;
/// Announcements kept.
const ANNOUNCEMENTS: usize = 2048;
/// EGC messages remembered after they close, to drop their repeats.
const EGC_DONE: usize = 512;

/// An Announcement of a message to a ship: what the NCS says about it
/// before the LES sends it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Announced {
    pub mes: u32,
    pub station: Station,
    pub logical_channel: u8,
    pub reference: u32,
    pub service: u8,
    pub priority: u8,
    pub sub_address: u8,
    pub presentation: u8,
    pub packets: u8,
    /// Bytes in the last packet; for ITA2 (presentation 6), its 5-bit
    /// characters (see [`last_count`]).
    pub last_count: u8,
    /// The NCS frame it came in.
    pub frame: Option<u16>,
}

impl Announced {
    /// The Announcement in a packet's fields, if it announces a message to
    /// a ship.
    pub fn from_fields(f: &Fields, frame: Option<u16>) -> Option<Announced> {
        match *f {
            Fields::Announcement {
                mes,
                station,
                service,
                priority,
                logical_channel: Some(logical_channel),
                message_reference: Some(reference),
                sub_address: Some(sub_address),
                presentation: Some(presentation),
                packets: Some(packets),
                last_count: Some(last_count),
                ..
            } => Some(Announced {
                mes,
                station,
                logical_channel,
                reference,
                service,
                priority,
                sub_address,
                presentation,
                packets,
                last_count,
                frame,
            }),
            _ => None,
        }
    }
}

/// Frames from `a` to `b`, the day's count wrapping.
fn frames_between(a: u16, b: u16) -> u32 {
    (u32::from(b) + FRAMES_PER_DAY - u32::from(a)) % FRAMES_PER_DAY
}

/// The Announcements heard, from every carrier: the NCS announces, the
/// LES's TDM carries the message, so one table serves every VFO.
#[derive(Debug, Default)]
pub struct Announcements {
    list: VecDeque<Announced>,
}

impl Announcements {
    pub fn new() -> Self {
        Self::default()
    }

    /// Keep an Announcement (one repeated in a later frame is kept once).
    pub fn add(&mut self, a: Announced) {
        if self.list.iter().rev().take(64).any(|b| {
            Announced {
                frame: a.frame,
                ..b.clone()
            } == a
        }) {
            return;
        }
        if self.list.len() == ANNOUNCEMENTS {
            self.list.pop_front();
        }
        self.list.push_back(a);
    }

    /// The newest Announcement for a station's logical channel, made at
    /// most [`ANNOUNCED_WITHIN_FRAMES`] before `frame` (when both frames
    /// are known).
    pub fn find(&self, station: u16, channel: u8, frame: Option<u16>) -> Option<&Announced> {
        self.list.iter().rev().find(|a| {
            a.station.number() == station
                && a.logical_channel == channel
                && match (a.frame, frame) {
                    (Some(at), Some(f)) => frames_between(at, f) <= ANNOUNCED_WITHIN_FRAMES,
                    _ => true,
                }
        })
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }
}

/// Where a message came from.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Origin {
    /// Message Data to a ship, on an LES's TDM.
    Direct {
        station: Station,
        logical_channel: u8,
        /// Its Announcement, when the NCS was heard announcing it.
        announced: Option<Announced>,
    },
    /// An EGC broadcast.
    Egc {
        service: u8,
        priority: u8,
        presentation: u8,
        message_sequence: u16,
        repetition: u8,
        /// The first packet's address block (see [`Fields::Egc`]).
        #[serde(serialize_with = "ser_hex")]
        address: Vec<u8>,
        /// Double header (parts 0x31 and 0x32) or single (0x30).
        double: bool,
    },
}

fn ser_hex<S: serde::Serializer>(b: &[u8], s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&packet::hex(b))
}

/// Why a message was closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Closed {
    /// Every packet it was to have came.
    Complete,
    /// No packet for a while.
    Timeout,
    /// The stream ended with it open.
    EndOfStream,
    /// A new message began on its channel.
    NextMessage,
}

/// A message, as whole as it came.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Message {
    pub origin: Origin,
    /// The frames of its first and last packets.
    pub first_frame: Option<u16>,
    pub last_frame: Option<u16>,
    /// The bytes, packet after packet; nothing in place of a missing one.
    #[serde(serialize_with = "ser_hex")]
    pub bytes: Vec<u8>,
    /// Packets received (EGC: parts).
    pub packets: u32,
    /// Packet numbers missing (EGC: packets with a part missing).
    pub missing: Vec<u8>,
    /// Packets that came twice, kept once.
    pub duplicates: u32,
    pub closed: Closed,
    /// Anything else worth saying ("last packet 60 bytes, announced 64").
    pub notes: Vec<String>,
    /// What the bytes are, with the evidence ([`content`]): given when
    /// the message closes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<Content>,
}

impl Message {
    /// Every packet came, and it was known how many to expect.
    pub fn complete(&self) -> bool {
        self.closed == Closed::Complete && self.missing.is_empty()
    }

    /// The text, when the bytes are text: as classified, or (not yet
    /// classified) when they read as IA5 ([`packet::ia5_text`]).
    pub fn text(&self) -> Option<String> {
        match &self.content {
            Some(c) => c.text.clone(),
            None => packet::ia5_text(&self.bytes),
        }
    }

    /// What is known of it besides its bytes, for the classifier.
    pub fn hints(&self) -> Hints {
        match &self.origin {
            Origin::Direct {
                station, announced, ..
            } => Hints {
                station: Some(station.number()),
                presentation: announced.as_ref().map(|a| a.presentation),
            },
            Origin::Egc { presentation, .. } => Hints {
                station: None,
                presentation: Some(*presentation),
            },
        }
    }

    /// One line in words.
    pub fn describe(&self) -> String {
        let mut s = match &self.origin {
            Origin::Direct {
                station,
                logical_channel,
                announced,
            } => {
                let mut s = format!(
                    "Message · LES {} channel {logical_channel}",
                    station.number()
                );
                if let Some(a) = announced {
                    s.push_str(&format!(
                        " · to MES {} · reference {} · {} · presentation {}",
                        a.mes,
                        a.reference,
                        packet::service_name(a.service),
                        a.presentation
                    ));
                }
                s
            }
            Origin::Egc {
                service,
                priority,
                message_sequence,
                ..
            } => format!(
                "EGC message {message_sequence} · {} · {}",
                packet::egc_service_name(*service),
                packet::priority_name(*priority)
            ),
        };
        s.push_str(&format!(
            " · {} packet(s), {} bytes · {}",
            self.packets,
            self.bytes.len(),
            match (self.closed, self.missing.is_empty()) {
                (Closed::Complete, true) => "complete".to_string(),
                (c, _) => {
                    let why = match c {
                        Closed::Complete => "closed",
                        Closed::Timeout => "no more came",
                        Closed::EndOfStream => "open at the end",
                        Closed::NextMessage => "next message began",
                    };
                    if self.missing.is_empty() {
                        format!("{why} (how many to expect unknown)")
                    } else {
                        format!("{why}, missing {:?}", self.missing)
                    }
                }
            }
        ));
        if self.duplicates > 0 {
            s.push_str(&format!(" · {} sent twice", self.duplicates));
        }
        for n in &self.notes {
            s.push_str(&format!(" · {n}"));
        }
        if let Some(c) = &self.content {
            s.push_str(&format!(" · {}", c.label()));
        }
        if let Some(t) = self.text() {
            s.push_str(&format!(": {:?}", packet::preview_text(&t)));
        }
        s
    }
}

/// A message on a logical channel, being put together.
#[derive(Debug)]
struct Pending {
    station: Station,
    channel: u8,
    parts: BTreeMap<u8, Vec<u8>>,
    first_frame: Option<u16>,
    last_frame: Option<u16>,
    last_at: f64,
    duplicates: u32,
}

/// An EGC message being put together.
#[derive(Debug)]
struct PendingEgc {
    origin: Origin,
    /// (packet number, part: 0 for 0x30 and 0x31, 1 for 0x32).
    parts: BTreeMap<(u8, u8), Vec<u8>>,
    /// The packet whose continuation flag is clear, once seen.
    last: Option<u8>,
    double: bool,
    first_frame: Option<u16>,
    last_frame: Option<u16>,
    last_at: f64,
    duplicates: u32,
}

/// Puts one carrier's packets together into messages.
///
/// Time is counted in frames (8.64 s), given by the caller: [`tick`] closes
/// what has waited too long.
///
/// [`tick`]: Assembler::tick
#[derive(Debug, Default)]
pub struct Assembler {
    direct: BTreeMap<(u16, u8), Pending>,
    egc: BTreeMap<u16, PendingEgc>,
    /// EGC messages closed, and whether whole: repeats of a whole one are
    /// dropped.
    egc_done: VecDeque<(u16, bool)>,
    now: f64,
    /// EGC packets dropped as repeats of a message already whole.
    pub egc_repeats: u64,
    /// Packets left out for a bad checksum.
    pub bad_packets: u64,
    /// Classifies each message as it closes, keeping the headers seen.
    classifier: Classifier,
}

impl Assembler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Messages being put together: (Message Data, EGC).
    pub fn open(&self) -> (usize, usize) {
        (self.direct.len(), self.egc.len())
    }

    /// The messages still open, as they stand (for showing; they stay
    /// open).
    pub fn open_messages(&self, ann: &Announcements) -> Vec<Message> {
        let mut out = Vec::new();
        for p in self.direct.values() {
            out.push(direct_message(p, ann, Closed::EndOfStream));
        }
        for p in self.egc.values() {
            out.push(egc_message(p, Closed::EndOfStream));
        }
        // Classified as they stand, the headers seen left as they are.
        for m in &mut out {
            m.content = Some(content::classify(&m.bytes, &m.hints()));
        }
        out
    }

    /// Classify the messages closed since `from`.
    fn classify(&mut self, out: &mut [Message], from: usize) {
        for m in &mut out[from..] {
            m.content = Some(self.classifier.classify(&m.bytes, &m.hints()));
        }
    }

    /// Take a packet that came in frame `frame` at time `now` (frames).
    pub fn packet(
        &mut self,
        p: &Packet,
        frame: Option<u16>,
        now: f64,
        ann: &Announcements,
        out: &mut Vec<Message>,
    ) {
        let from = out.len();
        self.take(p, frame, now, ann, out);
        self.classify(out, from);
    }

    fn take(
        &mut self,
        p: &Packet,
        frame: Option<u16>,
        now: f64,
        ann: &Announcements,
        out: &mut Vec<Message>,
    ) {
        self.now = now;
        if !matches!(p.kind, 0x2A | 0x30..=0x32) {
            return;
        }
        if p.check == Check::Bad {
            self.bad_packets += 1;
            return;
        }
        match p.fields() {
            Fields::MessageData {
                station,
                logical_channel,
                sequence,
                data,
            } => self.direct_packet(station, logical_channel, sequence, data, frame, ann, out),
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
                if let Some(&(_, whole)) = self.egc_done.iter().find(|d| d.0 == message_sequence) {
                    if whole {
                        self.egc_repeats += 1;
                        return;
                    }
                    // Came broken before: put together again from the
                    // repeat.
                    self.egc_done.retain(|d| d.0 != message_sequence);
                }
                let double = p.kind != 0x30;
                let e = self
                    .egc
                    .entry(message_sequence)
                    .or_insert_with(|| PendingEgc {
                        origin: Origin::Egc {
                            service,
                            priority,
                            presentation,
                            message_sequence,
                            repetition,
                            address,
                            double,
                        },
                        parts: BTreeMap::new(),
                        last: None,
                        double,
                        first_frame: frame,
                        last_frame: frame,
                        last_at: now,
                        duplicates: 0,
                    });
                let part = u8::from(p.kind == 0x32);
                match e.parts.entry((packet_sequence, part)) {
                    std::collections::btree_map::Entry::Occupied(_) => e.duplicates += 1,
                    std::collections::btree_map::Entry::Vacant(v) => {
                        v.insert(data);
                    }
                }
                e.double |= double;
                if !continuation {
                    e.last = Some(packet_sequence);
                }
                e.last_frame = frame;
                e.last_at = now;
                if egc_missing(e).is_empty() && e.last.is_some() {
                    let e = self.egc.remove(&message_sequence).expect("just there");
                    self.close_egc(message_sequence, e, Closed::Complete, out);
                }
            }
            _ => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn direct_packet(
        &mut self,
        station: Station,
        channel: u8,
        sequence: u8,
        data: Vec<u8>,
        frame: Option<u16>,
        ann: &Announcements,
        out: &mut Vec<Message>,
    ) {
        let key = (station.number(), channel);
        // A first packet unlike the one in hand: a new message on the
        // channel.
        if let Some(p) = self.direct.get(&key)
            && p.parts.get(&sequence).is_some_and(|d| *d != data)
            && sequence == 1
        {
            let p = self.direct.remove(&key).expect("just there");
            out.push(direct_message(&p, ann, Closed::NextMessage));
        }
        let now = self.now;
        let p = self.direct.entry(key).or_insert_with(|| Pending {
            station,
            channel,
            parts: BTreeMap::new(),
            first_frame: frame,
            last_frame: frame,
            last_at: now,
            duplicates: 0,
        });
        match p.parts.entry(sequence) {
            std::collections::btree_map::Entry::Occupied(_) => p.duplicates += 1,
            std::collections::btree_map::Entry::Vacant(v) => {
                v.insert(data);
            }
        }
        p.last_frame = frame;
        p.last_at = now;
        if let Some(a) = announcement(p, ann)
            && (1..=a.packets).all(|s| p.parts.contains_key(&s))
        {
            let p = self.direct.remove(&key).expect("just there");
            out.push(direct_message(&p, ann, Closed::Complete));
        }
    }

    fn close_egc(&mut self, seq: u16, e: PendingEgc, closed: Closed, out: &mut Vec<Message>) {
        let m = egc_message(&e, closed);
        if self.egc_done.len() == EGC_DONE {
            self.egc_done.pop_front();
        }
        self.egc_done.push_back((seq, m.complete()));
        out.push(m);
    }

    /// The time is `now` (frames): close what has waited too long, and
    /// direct messages whose Announcement has since been heard and whose
    /// packets are all in.
    pub fn tick(&mut self, now: f64, ann: &Announcements, out: &mut Vec<Message>) {
        let from = out.len();
        self.tick_in(now, ann, out);
        self.classify(out, from);
    }

    fn tick_in(&mut self, now: f64, ann: &Announcements, out: &mut Vec<Message>) {
        self.now = now;
        let keys: Vec<(u16, u8)> = self.direct.keys().copied().collect();
        for k in keys {
            let p = &self.direct[&k];
            let whole = announcement(p, ann)
                .is_some_and(|a| (1..=a.packets).all(|s| p.parts.contains_key(&s)));
            if whole || now - p.last_at > MESSAGE_TIMEOUT_FRAMES {
                let p = self.direct.remove(&k).expect("listed");
                let closed = if whole {
                    Closed::Complete
                } else {
                    Closed::Timeout
                };
                out.push(direct_message(&p, ann, closed));
            }
        }
        let keys: Vec<u16> = self
            .egc
            .iter()
            .filter(|(_, e)| now - e.last_at > EGC_TIMEOUT_FRAMES)
            .map(|(&k, _)| k)
            .collect();
        for k in keys {
            let e = self.egc.remove(&k).expect("listed");
            self.close_egc(k, e, Closed::Timeout, out);
        }
    }

    /// The stream ended: give back every message still open.
    pub fn finish(&mut self, ann: &Announcements, out: &mut Vec<Message>) {
        let from = out.len();
        self.finish_in(ann, out);
        self.classify(out, from);
    }

    fn finish_in(&mut self, ann: &Announcements, out: &mut Vec<Message>) {
        for (_, p) in std::mem::take(&mut self.direct) {
            out.push(direct_message(&p, ann, Closed::EndOfStream));
        }
        for (k, e) in std::mem::take(&mut self.egc) {
            self.close_egc(k, e, Closed::EndOfStream, out);
        }
    }
}

fn announcement<'a>(p: &Pending, ann: &'a Announcements) -> Option<&'a Announced> {
    ann.find(p.station.number(), p.channel, p.first_frame)
}

/// What an announcement's last count counts in a last packet of `bytes`
/// bytes: bytes, or for ITA2 (presentation 6) its 5-bit characters. Seen
/// on the air 2026-12-05: 18 ITA2 messages of 90 minutes, each announced
/// with ⌊bytes × 8 / 5⌋ (21 bytes, 33).
pub fn last_count(bytes: usize, presentation: u8) -> usize {
    if presentation == 6 {
        bytes * 8 / 5
    } else {
        bytes
    }
}

fn direct_message(p: &Pending, ann: &Announcements, closed: Closed) -> Message {
    let a = announcement(p, ann).cloned();
    let highest = p.parts.keys().next_back().copied().unwrap_or(0);
    let expected = a.as_ref().map_or(highest, |a| a.packets.max(highest));
    let missing: Vec<u8> = (1..=expected)
        .filter(|s| !p.parts.contains_key(s))
        .collect();
    let mut notes = Vec::new();
    if let Some(a) = &a
        && let Some(last) = p.parts.get(&a.packets)
        && last_count(last.len(), a.presentation) != usize::from(a.last_count)
    {
        let ita2 = if a.presentation == 6 {
            format!(" ({} ITA2 characters)", last_count(last.len(), 6))
        } else {
            String::new()
        };
        notes.push(format!(
            "last packet {} bytes{ita2}, announced {}",
            last.len(),
            a.last_count
        ));
    }
    if a.is_none() && closed == Closed::Complete {
        notes.push("no announcement".into());
    }
    let closed = if closed == Closed::Complete && a.is_none() {
        Closed::Timeout
    } else {
        closed
    };
    Message {
        origin: Origin::Direct {
            station: p.station,
            logical_channel: p.channel,
            announced: a,
        },
        first_frame: p.first_frame,
        last_frame: p.last_frame,
        bytes: p.parts.values().flatten().copied().collect(),
        packets: p.parts.len() as u32,
        missing,
        duplicates: p.duplicates,
        closed,
        notes,
        content: None,
    }
}

/// The packets of an EGC message with a part missing, up to the last one
/// (or the highest seen).
fn egc_missing(e: &PendingEgc) -> Vec<u8> {
    let highest = e.parts.keys().next_back().map_or(0, |k| k.0);
    let last = e.last.unwrap_or(highest).max(highest);
    let parts: &[u8] = if e.double { &[0, 1] } else { &[0] };
    (1..=last)
        .filter(|&s| parts.iter().any(|&q| !e.parts.contains_key(&(s, q))))
        .collect()
}

fn egc_message(e: &PendingEgc, closed: Closed) -> Message {
    let missing = egc_missing(e);
    let mut notes = Vec::new();
    if e.last.is_none() {
        notes.push("last packet not seen".into());
    }
    let mut origin = e.origin.clone();
    if let Origin::Egc { double, .. } = &mut origin {
        *double = e.double;
    }
    Message {
        origin,
        first_frame: e.first_frame,
        last_frame: e.last_frame,
        bytes: e.parts.values().flatten().copied().collect(),
        packets: e.parts.len() as u32,
        missing,
        duplicates: e.duplicates,
        closed: if closed == Closed::Complete && e.last.is_none() {
            Closed::Timeout
        } else {
            closed
        },
        notes,
        content: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packet::{checksum, header};

    fn sealed(mut p: Vec<u8>) -> Packet {
        let n = p.len();
        let c = checksum(&p).to_be_bytes();
        p[n - 2] = c[0];
        p[n - 1] = c[1];
        let h = header(&p).unwrap();
        assert_eq!(h.len, n);
        Packet {
            offset: 0,
            kind: h.kind,
            form: h.form,
            bytes: p,
            check: Check::Good,
            reassembled: false,
        }
    }

    /// Message Data for LES 121 (AOR-E), medium header.
    fn data(channel: u8, seq: u8, body: &[u8]) -> Packet {
        let mut p = vec![0xAA, (body.len() + 5) as u8, 0x55, channel, seq];
        p.extend_from_slice(body);
        p.extend([0, 0]);
        sealed(p)
    }

    /// An Announcement on the NCS, of a message to MES 1000009 on LES
    /// 121's channel `channel` (as seen live, with the count changed).
    fn announcement(channel: u8, packets: u8, last: u8, frame: u16) -> Announced {
        let p = sealed(vec![
            0x81, 0x11, 0x0F, 0x42, 0x49, 0x55, 0x2E, 0x5E, 0x00, channel, 0x03, 0x0D, 0x49, 0x00,
            0x00, packets, last, 0, 0,
        ]);
        Announced::from_fields(&p.fields(), Some(frame)).expect("an announcement")
    }

    /// EGC packet `seq` of message 26617 (METAREA III), part `kind`.
    fn egc(kind: u8, seq: u8, last: bool, text: &str) -> Packet {
        let mut p = vec![
            0x80 | kind,
            0,
            0x31,
            if last { 0x21 } else { 0xA1 },
            0x67,
            0xF9,
            seq,
            0x00,
            0x68,
            0x03,
            0xA2,
            0xF3,
        ];
        p.extend(text.bytes());
        p.extend([0, 0]);
        p[1] = (p.len() - 2) as u8;
        sealed(p)
    }

    #[test]
    fn a_message_closes_when_its_announced_packets_are_in() {
        let mut ann = Announcements::new();
        ann.add(announcement(144, 2, 4, 695));
        // The same Announcement heard again is kept once.
        ann.add(announcement(144, 2, 4, 696));
        assert_eq!(ann.len(), 1);
        let mut a = Assembler::new();
        let mut out = Vec::new();
        // Out of order, one twice.
        a.packet(&data(144, 2, b"TEST"), Some(701), 1.0, &ann, &mut out);
        a.packet(&data(144, 2, b"TEST"), Some(701), 1.0, &ann, &mut out);
        assert!(out.is_empty());
        a.packet(&data(144, 1, b"THIS IS A "), Some(700), 1.2, &ann, &mut out);
        assert_eq!(out.len(), 1);
        let m = &out[0];
        assert!(m.complete());
        assert_eq!(m.text().as_deref(), Some("THIS IS A TEST"));
        assert_eq!((m.packets, m.duplicates), (2, 1));
        let Origin::Direct { announced, .. } = &m.origin else {
            panic!("direct");
        };
        assert_eq!(announced.as_ref().unwrap().reference, 200009);
        assert!(m.notes.is_empty(), "{:?}", m.notes);
        assert_eq!(a.open(), (0, 0));
    }

    #[test]
    fn gaps_are_kept_and_nothing_is_lost_at_the_end() {
        let ann = Announcements::new();
        let mut a = Assembler::new();
        let mut out = Vec::new();
        a.packet(&data(10, 1, b"ONE "), Some(1), 0.0, &ann, &mut out);
        a.packet(&data(10, 3, b"THREE"), Some(1), 0.1, &ann, &mut out);
        // Unannounced: open until the timeout.
        a.tick(5.0, &ann, &mut out);
        assert!(out.is_empty());
        a.tick(0.1 + MESSAGE_TIMEOUT_FRAMES + 0.5, &ann, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].closed, Closed::Timeout);
        assert_eq!(out[0].missing, [2]);
        assert_eq!(out[0].bytes, b"ONE THREE");
        assert!(!out[0].complete());

        // A message open when the stream ends is given back.
        out.clear();
        a.packet(&data(11, 1, b"LAST"), Some(9), 10.0, &ann, &mut out);
        a.finish(&ann, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].closed, Closed::EndOfStream);
        assert_eq!(out[0].bytes, b"LAST");
    }

    /// ITA2 (presentation 6): the last count is of 5-bit characters, as
    /// on the air (21 bytes announced as 33).
    #[test]
    fn an_ita2_last_count_is_of_characters() {
        let mut ann = Announcements::new();
        let mut a6 = announcement(21, 1, 33, 100);
        a6.presentation = 6;
        ann.add(a6.clone());
        let mut a = Assembler::new();
        let mut out = Vec::new();
        a.packet(&data(21, 1, &[0x55; 21]), Some(105), 0.0, &ann, &mut out);
        assert!(out[0].notes.is_empty(), "{:?}", out[0].notes);
        assert!(out[0].complete());
        // Short of what was announced: said in characters too.
        let mut ann = Announcements::new();
        a6.logical_channel = 22;
        ann.add(a6);
        let mut out = Vec::new();
        a.packet(&data(22, 1, &[0x55; 19]), Some(105), 1.0, &ann, &mut out);
        assert_eq!(
            out[0].notes,
            ["last packet 19 bytes (30 ITA2 characters), announced 33"]
        );
    }

    #[test]
    fn a_short_last_packet_is_noted() {
        let mut ann = Announcements::new();
        ann.add(announcement(20, 1, 64, 100));
        let mut a = Assembler::new();
        let mut out = Vec::new();
        a.packet(&data(20, 1, &[b'x'; 60]), Some(105), 0.0, &ann, &mut out);
        assert_eq!(out[0].notes, ["last packet 60 bytes, announced 64"]);
        // An Announcement too long before is not this message's.
        let mut out = Vec::new();
        a.packet(&data(20, 1, b"later"), Some(100 + 31), 1.0, &ann, &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn egc_parts_in_order_and_repeats_dropped() {
        let mut a = Assembler::new();
        let ann = Announcements::new();
        let mut out = Vec::new();
        let packets = [
            egc(0x32, 1, false, "METAREA 3 ... EAST OF 22.30 "),
            egc(0x31, 1, false, "GALE WARNING ON "),
            egc(0x31, 2, true, "AND NORTH OF 34."),
            egc(0x32, 2, true, "00 CONTINUING"),
        ];
        for p in &packets {
            a.packet(p, Some(669), 0.0, &ann, &mut out);
        }
        assert_eq!(out.len(), 1);
        let m = &out[0];
        assert!(m.complete());
        assert_eq!(
            m.text().as_deref(),
            Some("GALE WARNING ON METAREA 3 ... EAST OF 22.30 AND NORTH OF 34.00 CONTINUING")
        );
        assert!(m.describe().starts_with(
            "EGC message 26617 · SafetyNET, NAVAREA/METAREA warning, MET forecast or piracy warning · safety · 4 packet(s)"
        ));
        // Sent again: dropped.
        for p in &packets {
            a.packet(p, Some(700), 3.0, &ann, &mut out);
        }
        assert_eq!(out.len(), 1);
        assert_eq!(a.egc_repeats, 4);

        // A message missing a part closes on the timeout, with the gap.
        let mut b = Assembler::new();
        let mut out = Vec::new();
        b.packet(&packets[1], Some(1), 0.0, &ann, &mut out);
        b.packet(&packets[2], Some(1), 0.0, &ann, &mut out);
        b.packet(&packets[3], Some(1), 0.0, &ann, &mut out);
        assert!(out.is_empty());
        b.tick(EGC_TIMEOUT_FRAMES + 1.0, &ann, &mut out);
        assert_eq!(out[0].missing, [1]);
        assert_eq!(out[0].closed, Closed::Timeout);
        // Its repeat, whole, comes out.
        let mut out = Vec::new();
        for p in &packets {
            b.packet(p, Some(9), 10.0, &ann, &mut out);
        }
        assert_eq!(out.len(), 1);
        assert!(out[0].complete());
    }

    #[test]
    fn bad_packets_are_left_out() {
        let ann = Announcements::new();
        let mut a = Assembler::new();
        let mut out = Vec::new();
        let mut p = data(5, 1, b"X");
        p.check = Check::Bad;
        a.packet(&p, Some(1), 0.0, &ann, &mut out);
        assert_eq!((a.bad_packets, a.open()), (1, (0, 0)));
    }
}
