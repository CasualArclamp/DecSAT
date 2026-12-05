//! What a message's bytes are: IA5, ITA2, 8-bit text, a known file, or
//! data that looks random. See `docs/DESIGN.md` §3f, "Content".
//!
//! Each message is tried in turn, and the answer comes with the evidence
//! for it and how sure it is, not as a bare label:
//!
//! 1. A file signature at the start (gzip and zlib only when they inflate).
//! 2. IA5: 7-bit, or with a parity bit in bit 7 found per message (EGC and
//!    most LES text send odd parity). Every printable character is kept.
//! 3. UTF-8, then ISO 8859-1.
//! 4. ITA2, 5 bits a character: every packing is tried and the one that
//!    reads most like text is kept (LES 112 sends least significant bit
//!    first, from bit 0 of byte 0). An LES's header in it is known
//!    plaintext.
//! 5. A header seen again and again from one LES ([`KNOWN_HEADERS`], and
//!    those this [`Classifier`] has seen), and the entropy of what follows
//!    it against that of random bytes of the same length: "likely
//!    encrypted or compressed" only from both, and never more than likely.
//!
//! The announced presentation code is a hint, reported, never the answer.

use std::collections::HashMap;
use std::io::Read;

use serde::Serialize;

/// Parity in bit 7 of IA5 text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Parity {
    /// Bit 7 always clear.
    None,
    Odd,
    Even,
}

/// How ITA2's 5-bit characters are packed into the bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Packing {
    /// Bits taken from each byte least significant first.
    pub byte_lsb_first: bool,
    /// Each character's bit 1 (ITA2's first, sent first on a line) comes
    /// first; otherwise its bit 5.
    pub bit1_first: bool,
    /// Bits skipped at the start.
    pub start_bit: u8,
    /// A space in figures shifts back to letters (some teleprinters).
    pub unshift_on_space: bool,
}

impl Packing {
    /// LES 112's (2026-12-03).
    pub const LES_112: Packing = Packing {
        byte_lsb_first: true,
        bit1_first: true,
        start_bit: 0,
        unshift_on_space: false,
    };

    fn describe(&self) -> String {
        let mut s = format!(
            "{} first",
            if self.byte_lsb_first {
                "least significant bit"
            } else {
                "most significant bit"
            }
        );
        if !self.bit1_first {
            s.push_str(", each character's bit 5 first");
        }
        if self.start_bit > 0 {
            s.push_str(&format!(", from bit {}", self.start_bit));
        }
        if self.unshift_on_space {
            s.push_str(", unshift on space");
        }
        s
    }
}

/// What the bytes are.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Kind {
    Empty,
    Ia5 {
        parity: Parity,
        /// Bytes whose parity is the other one.
        parity_errors: usize,
    },
    Ita2 {
        packing: Packing,
    },
    Utf8,
    Latin1,
    /// A file by its signature.
    File {
        format: String,
        /// Bytes it inflates to (gzip, zlib).
        inflated: Option<usize>,
    },
    /// Bytes that look random after any header: encrypted or compressed.
    LikelyEncrypted {
        /// A header seen again and again from this LES, in hex.
        header: Option<String>,
        body_bytes: usize,
    },
    /// A repeated header, and bytes after it that do not look random.
    Structured {
        header: String,
        seen: u32,
    },
    /// None of the above.
    Binary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    Low,
    Medium,
    High,
}

/// A message's bytes classified.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Content {
    #[serde(flatten)]
    pub kind: Kind,
    pub confidence: Confidence,
    /// Why, in words.
    pub evidence: Vec<String>,
    /// The text, when it is text (or a file that inflates to text).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

impl Content {
    /// In words, for a message's line.
    pub fn label(&self) -> String {
        match &self.kind {
            Kind::Empty => "empty".into(),
            Kind::Ia5 {
                parity,
                parity_errors,
            } => {
                let mut s = match parity {
                    Parity::None => "IA5 text".to_string(),
                    Parity::Odd => "IA5 text, odd parity".to_string(),
                    Parity::Even => "IA5 text, even parity".to_string(),
                };
                if *parity_errors > 0 {
                    s.push_str(&format!(" ({parity_errors} parity errors)"));
                }
                s
            }
            Kind::Ita2 { .. } => "ITA2 text".into(),
            Kind::Utf8 => "UTF-8 text".into(),
            Kind::Latin1 => "8-bit text (ISO 8859-1)".into(),
            Kind::File { format, inflated } => match inflated {
                Some(n) => format!("{format}, inflates to {n} bytes"),
                None => format.clone(),
            },
            Kind::LikelyEncrypted { header, body_bytes } => {
                let mut s =
                    format!("high entropy, likely encrypted or compressed ({body_bytes}-byte body");
                if let Some(h) = header {
                    s.push_str(&format!(", fixed header {h}"));
                }
                s.push(')');
                s
            }
            Kind::Structured { header, seen } => {
                format!("binary, fixed header {header} ({seen} seen)")
            }
            Kind::Binary => "binary".into(),
        }
    }
}

/// What is known of a message besides its bytes.
#[derive(Debug, Clone, Copy, Default)]
pub struct Hints {
    /// The LES it came from.
    pub station: Option<u16>,
    /// The announced presentation code: 0 IA5, 6 ITA2, 7 data seen on the
    /// air.
    pub presentation: Option<u8>,
}

/// Headers known to begin one LES's binary messages: (LES, header, what
/// was seen).
pub const KNOWN_HEADERS: &[(u16, [u8; 4], &str)] = &[(
    104,
    [0x45, 0x30, 0x10, 0x00],
    "LES 104's 20-byte messages: 52 seen on 2026-12-03, each this header \
     and 16 bytes that look random, on one logical channel every 17 frames",
)];

/// Messages with the same header from one LES before it is taken for a
/// fixed one.
const HEADER_SEEN: u32 = 3;
/// Share of IA5 bytes that must be printable (or CR, LF, tab).
const TEXT_SHARE: f64 = 0.95;
/// Share of bytes whose parity may be the other one, for IA5 with parity.
const PARITY_ERRORS: f64 = 0.03;
/// Entropy, as a share of random bytes' of the same length, from which
/// bytes look random.
const RANDOM_SHARE: f64 = 0.95;
/// Fewer bytes than this cannot be told from random.
const MIN_RANDOM_BYTES: usize = 12;
/// The most a gzip or zlib stream is inflated to.
const INFLATE_MAX: usize = 1 << 20;

#[derive(Debug, Default)]
struct Seen {
    count: u32,
    bodies: Vec<u64>,
}

/// Classifies messages, keeping the headers it has seen from each LES.
#[derive(Debug, Default)]
pub struct Classifier {
    headers: HashMap<(u16, [u8; 4]), Seen>,
}

impl Classifier {
    pub fn new() -> Self {
        Self::default()
    }

    /// Classify a message's bytes, and remember its header.
    pub fn classify(&mut self, bytes: &[u8], hints: &Hints) -> Content {
        let mut c = classify_bytes(bytes, hints, |h| self.header(hints.station, h, bytes));
        if let Some(p) = hints.presentation {
            c.evidence.push(format!(
                "announced presentation {p}{}",
                match p {
                    0 => " (IA5 text)",
                    6 => " (ITA2)",
                    7 => " (data)",
                    _ => "",
                }
            ));
        }
        c
    }

    /// Note a message's header; what is known of it, with this message.
    fn header(&mut self, station: Option<u16>, h: [u8; 4], bytes: &[u8]) -> HeaderSeen {
        let known = station.and_then(|s| {
            KNOWN_HEADERS
                .iter()
                .find(|(st, kh, _)| *st == s && *kh == h)
                .map(|k| k.2)
        });
        let Some(s) = station else {
            return HeaderSeen {
                known,
                count: 1,
                distinct: 1,
            };
        };
        let seen = self.headers.entry((s, h)).or_default();
        seen.count += 1;
        let body = hash(&bytes[4..]);
        if !seen.bodies.contains(&body) && seen.bodies.len() < 4096 {
            seen.bodies.push(body);
        }
        HeaderSeen {
            known,
            count: seen.count,
            distinct: seen.bodies.len() as u32,
        }
    }
}

struct HeaderSeen {
    known: Option<&'static str>,
    count: u32,
    distinct: u32,
}

fn hash(b: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    b.hash(&mut h);
    h.finish()
}

/// Classify without a [`Classifier`]'s memory of headers.
pub fn classify(bytes: &[u8], hints: &Hints) -> Content {
    classify_bytes(bytes, hints, |h| HeaderSeen {
        known: hints.station.and_then(|s| {
            KNOWN_HEADERS
                .iter()
                .find(|(st, kh, _)| *st == s && *kh == h)
                .map(|k| k.2)
        }),
        count: 1,
        distinct: 1,
    })
}

fn classify_bytes(
    bytes: &[u8],
    hints: &Hints,
    mut header: impl FnMut([u8; 4]) -> HeaderSeen,
) -> Content {
    if bytes.is_empty() {
        return Content {
            kind: Kind::Empty,
            confidence: Confidence::High,
            evidence: vec![],
            text: None,
        };
    }
    if let Some(c) = file(bytes) {
        return c;
    }
    if let Some(c) = ia5(bytes) {
        return with_base64(c);
    }
    if let Some(c) = eight_bit(bytes) {
        return with_base64(c);
    }
    if let Some(c) = ita2(bytes) {
        return c;
    }
    binary(bytes, hints, &mut header)
}

// ---- Files ----

fn file(b: &[u8]) -> Option<Content> {
    let sig = |format: &str, what: &str| Content {
        kind: Kind::File {
            format: format.into(),
            inflated: None,
        },
        confidence: Confidence::High,
        evidence: vec![format!("starts with {what}")],
        text: None,
    };
    if b.starts_with(b"PK\x03\x04") {
        return Some(sig("zip archive", "a zip local file header (PK 03 04)"));
    }
    if b.starts_with(b"%PDF-") {
        return Some(sig("PDF document", "%PDF-"));
    }
    if b.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some(sig("PNG image", "the PNG signature"));
    }
    if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some(sig("JPEG image", "a JPEG start of image (FF D8 FF)"));
    }
    let inflated = |format: &str, what: &str, out: Vec<u8>| {
        let inner = classify(&out, &Hints::default());
        let mut evidence = vec![
            format!("starts with {what} and inflates without error"),
            format!("inflated: {}", inner.label()),
        ];
        evidence.extend(inner.evidence.iter().map(|e| format!("inflated: {e}")));
        Content {
            kind: Kind::File {
                format: format.into(),
                inflated: Some(out.len()),
            },
            confidence: Confidence::High,
            evidence,
            text: inner.text,
        }
    };
    if b.starts_with(&[0x1F, 0x8B, 0x08]) {
        let mut out = Vec::new();
        let r = flate2::read::GzDecoder::new(b)
            .take(INFLATE_MAX as u64)
            .read_to_end(&mut out);
        if r.is_ok() && !out.is_empty() {
            return Some(inflated("gzip", "the gzip signature (1F 8B 08)", out));
        }
    }
    // zlib: deflate (CM 8) in a window up to 32 KiB, its header a multiple
    // of 31. Two bytes are weak alone: it must inflate too.
    if b.len() > 2
        && b[0] & 0x0F == 8
        && b[0] >> 4 <= 7
        && (u16::from(b[0]) << 8 | u16::from(b[1])) % 31 == 0
    {
        let mut out = Vec::new();
        let r = flate2::read::ZlibDecoder::new(b)
            .take(INFLATE_MAX as u64)
            .read_to_end(&mut out);
        if r.is_ok() && !out.is_empty() {
            return Some(inflated(
                "zlib stream",
                &format!("a zlib header ({:02X} {:02X})", b[0], b[1]),
                out,
            ));
        }
    }
    None
}

// ---- IA5 ----

/// Printable 7-bit, or CR, LF, tab.
fn printable7(c: u8) -> bool {
    (0x20..0x7F).contains(&c) || matches!(c, 9 | 10 | 13)
}

fn ia5(b: &[u8]) -> Option<Content> {
    let high = b.iter().filter(|&&x| x & 0x80 != 0).count();
    let (parity, errors) = if high == 0 {
        (Parity::None, 0)
    } else {
        let odd = b.iter().filter(|&&x| x.count_ones() % 2 == 1).count();
        let even = b.len() - odd;
        let (p, e) = if odd >= even {
            (Parity::Odd, even)
        } else {
            (Parity::Even, odd)
        };
        if e as f64 > PARITY_ERRORS * b.len() as f64 + 1.0 {
            return None;
        }
        (p, e)
    };
    let ok = b.iter().filter(|&&x| printable7(x & 0x7F)).count();
    let share = ok as f64 / b.len() as f64;
    if share < TEXT_SHARE {
        return None;
    }
    let mut evidence = vec![match parity {
        Parity::None => "7-bit (bit 7 always clear)".to_string(),
        p => format!(
            "{} parity in bit 7, {errors} of {} bytes the other",
            if p == Parity::Odd { "odd" } else { "even" },
            b.len()
        ),
    }];
    evidence.push(format!("{:.0} % printable", 100.0 * share));
    let confidence = if b.len() < 8 {
        Confidence::Low
    } else if errors > 0 || share < 0.99 {
        Confidence::Medium
    } else {
        Confidence::High
    };
    Some(Content {
        kind: Kind::Ia5 {
            parity,
            parity_errors: errors,
        },
        confidence,
        evidence,
        text: Some(lines(b.iter().map(|&x| char::from(x & 0x7F)))),
    })
}

/// Characters as text: CR and LF (in any mix: CR LF, LF CR, CR CR LF)
/// made newlines, a run with n LFs n of them (one at least); other control
/// characters dropped, every printable one kept.
fn lines(chars: impl Iterator<Item = char>) -> String {
    let mut t = String::new();
    let (mut run, mut lfs) = (false, 0usize);
    for c in chars {
        match c {
            '\r' | '\n' => {
                run = true;
                lfs += usize::from(c == '\n');
            }
            _ => {
                if run {
                    t.extend(std::iter::repeat_n('\n', lfs.max(1)));
                    (run, lfs) = (false, 0);
                }
                if c == '\t' || !c.is_control() {
                    t.push(c);
                }
            }
        }
    }
    if run {
        t.extend(std::iter::repeat_n('\n', lfs.max(1)));
    }
    t
}

// ---- 8-bit text ----

fn eight_bit(b: &[u8]) -> Option<Content> {
    if b.iter().all(|&x| x < 0x80) {
        return None;
    }
    if let Ok(s) = std::str::from_utf8(b) {
        let n = s.chars().count();
        let ok = s
            .chars()
            .filter(|&c| !c.is_control() || matches!(c, '\t' | '\n' | '\r'))
            .count();
        let wide = s.chars().filter(|c| !c.is_ascii()).count();
        if ok as f64 >= TEXT_SHARE * n as f64 {
            return Some(Content {
                kind: Kind::Utf8,
                confidence: if wide >= 2 {
                    Confidence::High
                } else {
                    Confidence::Medium
                },
                evidence: vec![format!(
                    "valid UTF-8, {wide} characters beyond ASCII, {:.0} % printable",
                    100.0 * ok as f64 / n as f64
                )],
                text: Some(lines(s.chars())),
            });
        }
    }
    let ok = b.iter().filter(|&&x| printable7(x) || x >= 0xA0).count();
    let letters = b.iter().filter(|x| x.is_ascii_alphabetic()).count();
    if ok as f64 >= TEXT_SHARE * b.len() as f64 && letters * 5 >= b.len() * 2 {
        let accented = b.iter().filter(|&&x| x >= 0xC0).count();
        return Some(Content {
            kind: Kind::Latin1,
            confidence: if accented >= 2 {
                Confidence::Medium
            } else {
                Confidence::Low
            },
            evidence: vec![format!(
                "{:.0} % printable as ISO 8859-1, {accented} accented letters, \
                 parity in bit 7 does not hold",
                100.0 * ok as f64 / b.len() as f64
            )],
            text: Some(lines(b.iter().map(|&x| char::from(x)))),
        });
    }
    None
}

// ---- Base64 inside text ----

/// Base64 lines, at least this many in a row, are decoded and classified.
const BASE64_LINES: usize = 3;

fn with_base64(mut c: Content) -> Content {
    let Some(text) = &c.text else {
        return c;
    };
    // A line of base64, 40 characters or more; a block's last line may be
    // shorter, a multiple of 4.
    let is_b64 = |l: &str, within: bool| {
        let l = l.trim_end();
        (l.len() >= 40 || within && !l.is_empty() && l.len().is_multiple_of(4))
            && l.bytes()
                .all(|x| x.is_ascii_alphanumeric() || matches!(x, b'+' | b'/' | b'='))
    };
    let mut blocks: Vec<String> = Vec::new();
    let mut cur: Vec<&str> = Vec::new();
    for l in text.lines().chain(std::iter::once("")) {
        if is_b64(l, !cur.is_empty()) {
            cur.push(l.trim_end());
        } else {
            if cur.len() >= BASE64_LINES {
                blocks.push(cur.concat());
            }
            cur.clear();
        }
    }
    for b in blocks {
        if let Some(raw) = base64(&b) {
            let inner = classify(&raw, &Hints::default());
            c.evidence.push(format!(
                "base64 inside: {} bytes, {}",
                raw.len(),
                inner.label()
            ));
        }
    }
    c
}

fn base64(s: &str) -> Option<Vec<u8>> {
    let val = |x: u8| -> Option<u32> {
        Some(match x {
            b'A'..=b'Z' => x - b'A',
            b'a'..=b'z' => x - b'a' + 26,
            b'0'..=b'9' => x - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let s = s.trim_end_matches('=');
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut n) = (0u32, 0);
    for x in s.bytes() {
        acc = acc << 6 | val(x)?;
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((acc >> n) as u8);
            acc &= (1 << n) - 1;
        }
    }
    Some(out)
}

// ---- ITA2 ----

const LTRS: u8 = 31;
const FIGS: u8 = 27;

/// ITA2 by code value, bit 1 the least significant: letters case.
const LETTERS: [char; 32] = [
    '\0', 'E', '\n', 'A', ' ', 'S', 'I', 'U', '\r', 'D', 'R', 'J', 'N', 'F', 'C', 'K', 'T', 'Z',
    'L', 'W', 'H', 'Y', 'P', 'Q', 'O', 'B', 'G', '\0', 'M', 'X', 'V', '\0',
];
/// Figures case (ITU-T S.2; WRU and bell dropped, the three national
/// places as the US teleprinter's ! & #).
const FIGURES: [char; 32] = [
    '\0', '3', '\n', '-', ' ', '\'', '8', '7', '\r', '\0', '4', '\0', ',', '!', ':', '(', '5', '+',
    ')', '2', '#', '6', '0', '1', '9', '?', '&', '\0', '.', '/', '=', '\0',
];

/// Decode `b` as ITA2 packed as `p`.
pub fn ita2_decode(b: &[u8], p: Packing) -> String {
    let bits = b.iter().flat_map(|&x| {
        (0..8).map(move |i| {
            if p.byte_lsb_first {
                (x >> i) & 1
            } else {
                (x >> (7 - i)) & 1
            }
        })
    });
    let bits: Vec<u8> = bits.skip(p.start_bit as usize).collect();
    let mut figs = false;
    let chars = bits.as_chunks::<5>().0.iter().filter_map(|g| {
        let code = g.iter().enumerate().fold(0u8, |a, (k, &bit)| {
            let at = if p.bit1_first { k } else { 4 - k };
            a | bit << at
        });
        match code {
            LTRS => {
                figs = false;
                None
            }
            FIGS => {
                figs = true;
                None
            }
            c => {
                let ch = if figs {
                    FIGURES[c as usize]
                } else {
                    LETTERS[c as usize]
                };
                if ch == ' ' && p.unshift_on_space {
                    figs = false;
                }
                Some(ch)
            }
        }
    });
    lines(chars.filter(|&c| c != '\0'))
}

/// English letter frequencies, A to Z, %.
const ENGLISH: [f64; 26] = [
    8.2, 1.5, 2.8, 4.3, 12.7, 2.2, 2.0, 6.1, 7.0, 0.15, 0.77, 4.0, 2.4, 6.7, 7.5, 1.9, 0.095, 6.0,
    6.3, 9.1, 2.8, 0.98, 2.4, 0.15, 2.0, 0.074,
];

/// Common English words, and words of weather and position reports: a
/// word of text is one of these far more often than chance spells one.
const WORDS: &[&str] = &[
    "THE",
    "OF",
    "AND",
    "TO",
    "IN",
    "IS",
    "IT",
    "FOR",
    "ON",
    "AT",
    "BE",
    "BY",
    "WITH",
    "AS",
    "THIS",
    "THAT",
    "FROM",
    "ARE",
    "WAS",
    "WILL",
    "OR",
    "AN",
    "NOT",
    "WE",
    "YOU",
    "ALL",
    "HAS",
    "HAVE",
    "OUR",
    "YOUR",
    "PLEASE",
    "ANY",
    "NO",
    "IF",
    "BUT",
    "CAN",
    "BEEN",
    "ONE",
    "TWO",
    "NEW",
    "OUT",
    "UP",
    "OVER",
    "NEXT",
    "AFTER",
    "BEFORE",
    "UNTIL",
    "THEN",
    "THERE",
    "WHICH",
    "MESSAGE",
    "MSG",
    "SHIP",
    "VESSEL",
    "PORT",
    "SEA",
    "WIND",
    "WAVE",
    "WAVES",
    "SWELL",
    "WEATHER",
    "FORECAST",
    "ROUTE",
    "COURSE",
    "SPEED",
    "KNOTS",
    "KTS",
    "POSITION",
    "POS",
    "UTC",
    "LAT",
    "LON",
    "NORTH",
    "SOUTH",
    "EAST",
    "WEST",
    "N",
    "S",
    "E",
    "W",
    "NE",
    "NW",
    "SE",
    "SW",
    "DATE",
    "TIME",
    "DAY",
    "DAYS",
    "HOURS",
    "HRS",
    "ETA",
    "ETD",
    "NM",
    "MILES",
    "METRES",
    "METERS",
    "M",
    "HEIGHT",
    "WARNING",
    "GALE",
    "STORM",
    "AREA",
    "LES",
    "REF",
    "RE",
    "TO",
    "CC",
    "SUBJECT",
    "DEAR",
    "CAPTAIN",
    "MASTER",
    "REGARDS",
    "BRGDS",
    "BEST",
    "THANKS",
    "INFO",
    "ADVICE",
    "RECOMMEND",
    "RECOMMENDED",
    "EXPECTED",
    "CURRENT",
    "FUEL",
    "CARGO",
    "VOYAGE",
    "NOON",
    "REPORT",
    "STOP",
    "END",
    "NNNN",
    "OK",
    "YES",
    "PLS",
    "PSE",
    "ABOUT",
    "ALSO",
];

/// How much `t` reads like text.
#[derive(Debug, Clone, Copy)]
struct Score {
    /// Mean log-likelihood ratio of its letters, English against uniform.
    letters: f64,
    /// Spaces and line ends, a share of the characters (English ~0.17).
    spaces: f64,
    /// Words (of letters, two or more) that are in [`WORDS`].
    known: f64,
    /// How many words are in [`WORDS`].
    known_words: usize,
    words: usize,
}

impl Score {
    fn total(&self) -> f64 {
        self.letters + 3.0 * self.known - 3.0 * (self.spaces - 0.17).abs()
    }
}

fn text_score(t: &str) -> Score {
    let mut ll = 0.0;
    let mut letters = 0usize;
    for c in t.chars().filter(|c| c.is_ascii_uppercase()) {
        ll += (ENGLISH[(c as u8 - b'A') as usize] / 100.0 * 26.0).ln();
        letters += 1;
    }
    let chars = t.chars().count();
    let spaces = t.chars().filter(|&c| c == ' ' || c == '\n').count();
    let words: Vec<&str> = t
        .split(|c: char| !c.is_ascii_uppercase())
        .filter(|w| !w.is_empty())
        .collect();
    let known = words.iter().filter(|w| WORDS.contains(w)).count();
    Score {
        letters: ll / letters.max(1) as f64,
        spaces: spaces as f64 / chars.max(1) as f64,
        known: known as f64 / words.len().max(1) as f64,
        known_words: known,
        words: words.len(),
    }
}

/// Whether the best packing's text reads as text: calibrated on random
/// bytes and on report text (`tests::ita2_test_is_not_passed_by_chance`).
fn ita2_reads(s: &Score) -> bool {
    s.words >= 6
        && s.known_words >= ITA2_KNOWN_WORDS
        && s.letters >= ITA2_LETTERS
        && s.known >= ITA2_KNOWN
        && (0.08..0.35).contains(&s.spaces)
}

/// Least mean letter log-likelihood ratio for ITA2.
const ITA2_LETTERS: f64 = 0.2;
/// Least share of known words for ITA2.
const ITA2_KNOWN: f64 = 0.25;
/// Fewest known words for ITA2: in 3000 random messages of 20 to 64
/// bytes, one or two read as text without it, none with.
const ITA2_KNOWN_WORDS: usize = 4;

/// An LES header with its date and time, as LES 112 begins its messages
/// ("NL BURUM LES  3-DEC-2026 18:37:53 064217"): " LES ", then
/// `D-MON-YYYY HH:MM:SS` within the first 80 characters. Chance spells
/// that in no packing of any length (`ita2_test_is_not_passed_by_chance`),
/// so the header is enough: its terminal's name ("WESC X") need not read
/// as English.
fn les_header(t: &str) -> Option<String> {
    let head: String = t.chars().take(80).collect();
    let i = head.find(" LES ")?;
    let line = head.lines().find(|l| l.contains(" LES "))?;
    let months = [
        "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
    ];
    let b = &head.as_bytes()[i..];
    let digits = |at: usize, n: usize| {
        b.get(at..at + n)
            .is_some_and(|d| d.iter().all(u8::is_ascii_digit))
    };
    let dated = (1..b.len()).any(|k| {
        // k: the '-' before the month, a digit of the day before it.
        b[k] == b'-'
            && b[k - 1].is_ascii_digit()
            && months
                .iter()
                .any(|m| b.get(k + 1..k + 4) == Some(m.as_bytes()))
            && b.get(k + 4) == Some(&b'-')
            && digits(k + 5, 4)
            && b.get(k + 9) == Some(&b' ')
            && digits(k + 10, 2)
            && b.get(k + 12) == Some(&b':')
            && digits(k + 13, 2)
            && b.get(k + 15) == Some(&b':')
            && digits(k + 16, 2)
    });
    dated.then(|| line.trim().to_string())
}

fn ita2(b: &[u8]) -> Option<Content> {
    // Fewer characters than this cannot be told from chance.
    if b.len() * 8 / 5 < 16 {
        return None;
    }
    // A packing that gives an LES header wins over any score: a short
    // message of call numbers and "TEST" has few common words, and some
    // wrong packing of it scores higher.
    let mut best: Option<(bool, Score, Packing, String)> = None;
    for byte_lsb_first in [true, false] {
        for bit1_first in [true, false] {
            for start_bit in 0..5 {
                for unshift_on_space in [false, true] {
                    let p = Packing {
                        byte_lsb_first,
                        bit1_first,
                        start_bit,
                        unshift_on_space,
                    };
                    let t = ita2_decode(b, p);
                    let s = text_score(&t);
                    let h = les_header(&t).is_some();
                    if best
                        .as_ref()
                        .is_none_or(|b| (h, s.total()) > (b.0, b.1.total()))
                    {
                        best = Some((h, s, p, t));
                    }
                }
            }
        }
    }
    let (has_header, score, packing, text) = best?;
    let header = les_header(&text).filter(|_| has_header);
    if !(ita2_reads(&score) || has_header) {
        return None;
    }
    let (score, ok) = (score.total(), score.known);
    let mut evidence = vec![
        format!("ITA2, {}", packing.describe()),
        format!(
            "{:.0} % of the words common English or report words (text score {score:.1})",
            100.0 * ok
        ),
    ];
    if let Some(h) = &header {
        evidence.push(format!("begins with an LES header: {h:?}"));
    }
    Some(Content {
        kind: Kind::Ita2 { packing },
        confidence: if header.is_some() || score >= 2.0 {
            Confidence::High
        } else {
            Confidence::Medium
        },
        evidence,
        text: Some(text),
    })
}

// ---- Binary ----

/// Shannon entropy, bits a byte, of the bytes as counted.
pub fn entropy(b: &[u8]) -> f64 {
    let mut n = [0usize; 256];
    for &x in b {
        n[x as usize] += 1;
    }
    let len = b.len() as f64;
    n.iter()
        .filter(|&&k| k > 0)
        .map(|&k| {
            let p = k as f64 / len;
            -p * p.log2()
        })
        .sum()
}

/// The entropy [`entropy`] gives random bytes of length `n`, on average:
/// short of 8 bits, for so few bytes cannot show every value. Counted
/// over random bytes up to 256 (a fixed generator, so the same each
/// time), Miller and Madow's correction beyond.
pub fn random_entropy(n: usize) -> f64 {
    if n == 0 {
        return 0.0;
    }
    if n > 256 {
        return 8.0 - 255.0 / (2.0 * n as f64 * std::f64::consts::LN_2);
    }
    let mut s = 0x9E37_79B9_7F4A_7C15u64 ^ n as u64;
    let mut next = || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        (s >> 24) as u8
    };
    const TRIALS: usize = 64;
    (0..TRIALS)
        .map(|_| {
            let b: Vec<u8> = (0..n).map(|_| next()).collect();
            entropy(&b)
        })
        .sum::<f64>()
        / TRIALS as f64
}

fn binary(b: &[u8], _hints: &Hints, header: &mut impl FnMut([u8; 4]) -> HeaderSeen) -> Content {
    let mut evidence = Vec::new();
    let seen = (b.len() >= 8).then(|| header([b[0], b[1], b[2], b[3]]));
    let fixed = seen
        .as_ref()
        .filter(|s| s.known.is_some() || s.count >= HEADER_SEEN);
    let h = hex4(b);
    if let Some(s) = fixed {
        if let Some(k) = s.known {
            evidence.push(format!("header {h}: {k}"));
        }
        if s.count > 1 {
            evidence.push(format!(
                "header {h} seen {} times from this LES, {} different bodies",
                s.count, s.distinct
            ));
        }
    }
    let body = if fixed.is_some() { &b[4..] } else { b };
    let printable = b.iter().filter(|&&x| printable7(x)).count();
    evidence.push(format!(
        "{:.0} % printable",
        100.0 * printable as f64 / b.len() as f64
    ));
    let (e, r) = (entropy(body), random_entropy(body.len()));
    let random = body.len() >= MIN_RANDOM_BYTES && e >= RANDOM_SHARE * r;
    if body.len() >= MIN_RANDOM_BYTES {
        evidence.push(format!(
            "entropy {e:.2} bits a byte over {} bytes, {:.0} % of random bytes' ({r:.2})",
            body.len(),
            100.0 * e / r
        ));
    } else {
        evidence.push(format!("{} bytes: too few to tell from random", body.len()));
    }
    if random {
        for block in [16, 8] {
            if body.len() % block == 0 {
                evidence.push(format!(
                    "{} bytes, a multiple of {block} (a block cipher's block)",
                    body.len()
                ));
                break;
            }
        }
        evidence.push("no file or compression signature".into());
        let repeated_diff = fixed.is_some_and(|s| s.distinct >= 2 || s.known.is_some());
        let confidence = if body.len() >= 64 && e >= 0.97 * r || repeated_diff && body.len() >= 16 {
            Confidence::High
        } else if body.len() >= 16 {
            Confidence::Medium
        } else {
            Confidence::Low
        };
        return Content {
            kind: Kind::LikelyEncrypted {
                header: fixed.map(|_| h),
                body_bytes: body.len(),
            },
            confidence,
            evidence,
            text: None,
        };
    }
    if let Some(s) = fixed {
        return Content {
            kind: Kind::Structured {
                header: h,
                seen: s.count,
            },
            confidence: Confidence::Medium,
            evidence,
            text: None,
        };
    }
    Content {
        kind: Kind::Binary,
        confidence: Confidence::Low,
        evidence,
        text: None,
    }
}

fn hex4(b: &[u8]) -> String {
    crate::packet::hex(&b[..4.min(b.len())])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(hex: &str) -> Vec<u8> {
        hex.split_whitespace()
            .map(|h| u8::from_str_radix(h, 16).unwrap())
            .collect()
    }

    /// Odd parity in bit 7, as on air.
    fn odd(s: &str) -> Vec<u8> {
        s.bytes()
            .map(|c| if c.count_ones() % 2 == 0 { c | 0x80 } else { c })
            .collect()
    }

    /// `t` as ITA2 packed as LES 112 packs it.
    fn ita2_encode(t: &str) -> Vec<u8> {
        let mut bits = Vec::new();
        let mut figs = false;
        let put = |code: u8, bits: &mut Vec<u8>| bits.extend((0..5).map(|k| (code >> k) & 1));
        for c in t.chars() {
            let (want_figs, code) =
                if let Some(k) = LETTERS.iter().position(|&l| l == c && c != '\0') {
                    (None, k as u8)
                } else {
                    let k = FIGURES.iter().position(|&f| f == c).expect("in ITA2");
                    (Some(true), k as u8)
                };
            match want_figs {
                Some(true) if !figs => {
                    put(FIGS, &mut bits);
                    figs = true;
                }
                None if figs && !matches!(c, ' ' | '\r' | '\n') => {
                    put(LTRS, &mut bits);
                    figs = false;
                }
                _ => {}
            }
            put(code, &mut bits);
        }
        bits.chunks(8)
            .map(|g| g.iter().enumerate().fold(0u8, |a, (i, &b)| a | b << i))
            .collect()
    }

    /// Random bytes from a fixed generator.
    fn random(n: usize, seed: u64) -> Vec<u8> {
        let mut s = seed.max(1);
        (0..n)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                (s >> 32) as u8
            })
            .collect()
    }

    #[test]
    fn ia5_of_the_air() {
        // The Message Performance Verification test: 7-bit.
        let mpv = b"abcdefghijklmnopqrstuvwxyz1234567890ABCDEFGHIJKLMNOPQRSTUVWXYZ-!";
        let c = classify(mpv, &Hints::default());
        assert_eq!(
            c.kind,
            Kind::Ia5 {
                parity: Parity::None,
                parity_errors: 0
            }
        );
        assert_eq!(c.confidence, Confidence::High);
        assert_eq!(c.text.as_deref(), Some(std::str::from_utf8(mpv).unwrap()));
        // The METAREA III gale warning's start, odd parity as received.
        let gale = bytes(
            "C7 C1 4C 45 20 57 C1 52 CE 49 CE C7 20 4F CE 20 CD 45 54 C1 52 45 C1 20 B3 0D 8A",
        );
        let c = classify(&gale, &Hints::default());
        assert_eq!(
            c.kind,
            Kind::Ia5 {
                parity: Parity::Odd,
                parity_errors: 0
            }
        );
        assert_eq!(c.text.as_deref(), Some("GALE WARNING ON METAREA 3\n"));
    }

    /// Unlike SatDump: `$` and spaces kept, the last character too, and a
    /// byte with the wrong parity counted, not dropped.
    #[test]
    fn every_character_is_kept() {
        let mut b = odd("PRICE $5 PER  WORD. END");
        b[3] ^= 0x80;
        let c = classify(&b, &Hints::default());
        assert_eq!(
            c.kind,
            Kind::Ia5 {
                parity: Parity::Odd,
                parity_errors: 1
            }
        );
        assert_eq!(c.text.as_deref(), Some("PRICE $5 PER  WORD. END"));
        assert_eq!(c.confidence, Confidence::Medium);
    }

    #[test]
    fn line_ends_in_any_mix() {
        assert_eq!(
            lines("A\r\nB\n\rC\r\r\nD\n\nE\rF".chars()),
            "A\nB\nC\nD\n\nE\nF"
        );
    }

    #[test]
    fn eight_bit_text() {
        let c = classify(
            "Mesaj: gemi limana yaklaşıyor, hız düşük.".as_bytes(),
            &Hints::default(),
        );
        assert_eq!(c.kind, Kind::Utf8);
        assert!(c.text.unwrap().contains("yaklaşıyor"));
        let latin: Vec<u8> = "Llegada prevista a puerto: mañana, según el capitán. Atención."
            .chars()
            .map(|c| c as u32 as u8)
            .collect();
        let c = classify(&latin, &Hints::default());
        assert_eq!(c.kind, Kind::Latin1);
        assert!(c.text.unwrap().contains("mañana"));
    }

    const LES_112_TEXT: &str = "\r\nNL BURUM LES   3-DEC-2026 19:12:07 123456\r\n\r\n\
        WEATHERNEWS ROUTE ADVICE\r\nPOSITION 47-12N 008-30W AT 1800 UTC.\r\n\
        WIND SW 25 KNOTS, SEA 3.5 METRES, SWELL W 4 METRES.\r\n\
        RECOMMEND COURSE 245 AND SPEED 12 KNOTS UNTIL FURTHER NOTICE.\r\n";

    #[test]
    fn ita2_as_les_112_packs_it() {
        let b = ita2_encode(LES_112_TEXT);
        let c = classify(&b, &Hints::default());
        assert_eq!(
            c.kind,
            Kind::Ita2 {
                packing: Packing::LES_112
            },
            "{c:?}"
        );
        assert_eq!(c.confidence, Confidence::High);
        let t = c.text.unwrap();
        assert!(
            t.starts_with("\nNL BURUM LES   3-DEC-2026 19:12:07 123456\n\nWEATHERNEWS"),
            "{t}"
        );
        assert!(t.contains("47-12N 008-30W"), "{t}");
        assert!(
            c.evidence.iter().any(|e| e.contains("LES header")),
            "{:?}",
            c.evidence
        );
    }

    /// Other packings are found too.
    #[test]
    fn ita2_other_packings() {
        let b = ita2_encode(LES_112_TEXT);
        // Most significant bit first: each byte's bits turned round.
        let msb: Vec<u8> = b.iter().map(|x| x.reverse_bits()).collect();
        let c = classify(&msb, &Hints::default());
        assert!(
            matches!(c.kind, Kind::Ita2 { packing } if !packing.byte_lsb_first && packing.bit1_first),
            "{c:?}"
        );
        // Three bits in.
        let mut shifted = vec![0u8; b.len() + 1];
        for (i, &x) in b.iter().enumerate() {
            shifted[i] |= x << 3;
            shifted[i + 1] |= x >> 5;
        }
        let c = classify(&shifted, &Hints::default());
        assert!(
            matches!(c.kind, Kind::Ita2 { packing } if packing.start_bit == 3),
            "{c:?}"
        );
    }

    /// LES 112's message as SatDump kept it (2026-12-03): every byte from
    /// 0x80 up turned into a space. What is left still reads as its header,
    /// least significant bit first.
    #[test]
    fn ita2_of_les_112_through_satdump() {
        let kept = bytes("48 30 49 20 51 20 13 19 0A 20 17 5A 7E 2D 20 20 40 7E 02 21 61 20 14 20");
        let t = ita2_decode(&kept, Packing::LES_112);
        assert!(t.starts_with("\nNL "), "{t:?}");
        assert!(t.contains("LES"), "{t:?}");
    }

    /// LES 112's test message, live (2026-12-05), its first packet only:
    /// few common words, so only its header says it is ITA2. The terminal
    /// number and name in its header are masked (0s and As, re-encoded).
    #[test]
    fn ita2_of_les_112_live() {
        let b = bytes(
            "48 30 49 F2 51 87 13 19 0A D9 D6 5A 6B AD B5 D6 FF 31 C6 20 83 90 0D C7 4F C1 \
             ED 31 ED AC E4 06 07 AD B3 97 60 3C 6D 38 04 09 24 90 F8 30 14 48 60 28 90 C0 \
             50 20 37",
        );
        let c = classify(&b, &Hints::default());
        assert!(
            matches!(c.kind, Kind::Ita2 { packing } if packing == Packing::LES_112),
            "{c:?}"
        );
        assert_eq!(c.confidence, Confidence::High);
        let t = c.text.unwrap();
        assert!(
            t.contains("BURUM LES") && t.contains("5-DEC-2026 13:50:01"),
            "{t:?}"
        );
        assert!(t.contains("TEST TEST TEST"), "{t:?}");
    }

    /// Another live LES 112 message (2026-12-05), 47 bytes: its header and
    /// "5454". Its terminal's name (masked here as Xs, as the number is
    /// as 0s) does not read as English, and need not.
    #[test]
    fn ita2_header_with_a_name_unlike_english() {
        let b = bytes(
            "48 30 49 F2 51 87 13 19 0A D9 D6 5A 6B AD B5 D6 FF DE 7B 27 9D 90 0D C7 4F C1 \
             ED 31 ED AC E4 42 67 83 0B 97 40 0C EB 35 04 09 24 90 80 0A 2A",
        );
        let c = classify(&b, &Hints::default());
        assert!(
            matches!(c.kind, Kind::Ita2 { packing } if packing == Packing::LES_112),
            "{c:?}"
        );
        assert_eq!(c.confidence, Confidence::High);
        assert!(c.text.unwrap().contains("5-DEC-2026 15:03:31"));
    }

    #[test]
    fn random_bytes_are_not_text() {
        for (n, seed) in [(20, 1), (46, 2), (64, 3), (200, 4), (1000, 5), (2048, 6)] {
            for k in 0..20 {
                let b = random(n, seed * 1000 + k);
                let c = classify(&b, &Hints::default());
                assert!(
                    matches!(c.kind, Kind::LikelyEncrypted { .. } | Kind::Binary),
                    "{n} bytes, seed {}: {c:?}",
                    seed * 1000 + k
                );
            }
        }
    }

    /// LES 104's 20-byte messages: its known header and 16 random-looking
    /// bytes (live, 2026-12-04).
    #[test]
    fn les_104_binary() {
        let b = bytes("45 30 10 00 07 2E 78 07 85 5F DA 31 2A B3 4B 8D 3B 8C 9E AB");
        let hints = Hints {
            station: Some(104),
            presentation: Some(7),
        };
        let mut cl = Classifier::new();
        let c = cl.classify(&b, &hints);
        assert_eq!(
            c.kind,
            Kind::LikelyEncrypted {
                header: Some("45 30 10 00".into()),
                body_bytes: 16
            },
            "{c:?}"
        );
        assert_eq!(c.confidence, Confidence::High);
        assert!(c.evidence.iter().any(|e| e.contains("multiple of 16")));
        assert!(c.evidence.iter().any(|e| e.contains("presentation 7")));
        assert_eq!(
            c.label(),
            "high entropy, likely encrypted or compressed (16-byte body, fixed header 45 30 10 00)"
        );
    }

    /// LES 21's 46 bytes (AOR-W, the 78 kS/s recording of 2026-11-13),
    /// taken for random until this classifier read them: ITA2, packed as
    /// LES 112 packs it, beginning with an LES header as LES 121's IA5
    /// messages do ("ASG 21 LES … 5-DEC-2026 …"). The number and name
    /// before "MAIL" are masked (0s and As, re-encoded).
    #[test]
    fn les_21_ita2() {
        let b = bytes(
            "A3 68 B2 E7 25 5F 86 42 F6 B5 FC 5A 7E ED E1 F3 92 1B C6 67 D8 EF 31 ED AC E4 42 07 \
             8D 83 81 58 6B AD B5 7F 8C 31 C6 D8 8E 7C 3E 8C 44 42",
        );
        let c = classify(&b, &Hints::default());
        assert_eq!(
            c.kind,
            Kind::Ita2 {
                packing: Packing::LES_112
            },
            "{c:?}"
        );
        assert_eq!(c.confidence, Confidence::High);
        assert!(
            c.text
                .as_deref()
                .is_some_and(|t| t.starts_with("ASG 21 LES 10.10.107.21 13-NOV-2026 15:58:53")),
            "{c:?}"
        );
    }

    /// Random bytes with no header known: likely encrypted, no more.
    #[test]
    fn random_binary_is_likely_encrypted() {
        let c = classify(&random(46, 21), &Hints::default());
        assert!(
            matches!(
                c.kind,
                Kind::LikelyEncrypted {
                    header: None,
                    body_bytes: 46
                }
            ),
            "{c:?}"
        );
        assert_eq!(c.confidence, Confidence::Medium);
    }

    /// A header the classifier has seen three times from one LES is fixed;
    /// what follows it, not random, makes it structured.
    #[test]
    fn repeated_headers_are_learned() {
        let mut cl = Classifier::new();
        let hints = Hints {
            station: Some(150),
            presentation: None,
        };
        let msg = |k: u8| {
            let mut b = vec![0xD1, 0x02, 0x00, 0x7F];
            b.extend([1, 0, 0, 0, k, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0x80]);
            b
        };
        let kinds: Vec<Kind> = (0..3).map(|k| cl.classify(&msg(k), &hints).kind).collect();
        assert_eq!(kinds[0], Kind::Binary);
        assert_eq!(
            kinds[2],
            Kind::Structured {
                header: "D1 02 00 7F".into(),
                seen: 3
            }
        );
    }

    #[test]
    fn files_by_signature() {
        use std::io::Write;
        let text = odd("COMPRESSED REPORT FOLLOWS. ALL WELL ON BOARD.\r\n").repeat(20);
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(&text).unwrap();
        let gz = gz.finish().unwrap();
        let c = classify(&gz, &Hints::default());
        assert_eq!(
            c.kind,
            Kind::File {
                format: "gzip".into(),
                inflated: Some(text.len())
            }
        );
        assert!(c.text.unwrap().starts_with("COMPRESSED REPORT"));
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(&text).unwrap();
        let c = classify(&z.finish().unwrap(), &Hints::default());
        assert!(matches!(c.kind, Kind::File { ref format, .. } if format == "zlib stream"));
        let c = classify(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n1 0 obj", &Hints::default());
        assert!(matches!(c.kind, Kind::File { ref format, .. } if format == "PDF document"));
        // A zlib-like start that does not inflate is not a file.
        let mut b = random(64, 77);
        b[0] = 0x78;
        b[1] = 0x9C;
        let c = classify(&b, &Hints::default());
        assert!(!matches!(c.kind, Kind::File { .. }), "{c:?}");
    }

    #[test]
    fn base64_in_text_is_looked_into() {
        let raw = random(300, 9);
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut enc = String::new();
        for g in raw.chunks(3) {
            let v = g
                .iter()
                .enumerate()
                .fold(0u32, |a, (i, &b)| a | (b as u32) << (16 - 8 * i));
            for i in 0..=g.len() {
                enc.push(alphabet[(v >> (18 - 6 * i) & 63) as usize] as char);
            }
        }
        let body: Vec<String> = enc
            .as_bytes()
            .chunks(76)
            .map(|l| String::from_utf8(l.to_vec()).unwrap())
            .collect();
        let msg = format!(
            "From: ship\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n",
            body.join("\r\n")
        );
        let c = classify(&odd(&msg), &Hints::default());
        assert!(matches!(c.kind, Kind::Ia5 { .. }));
        assert!(
            c.evidence
                .iter()
                .any(|e| e.starts_with("base64 inside: 300 bytes, high entropy")),
            "{:?}",
            c.evidence
        );
    }

    /// The best of every packing of random bytes does not read as text
    /// (3000 a length, 20 to 250 bytes, before the thresholds were set);
    /// report text does, long and short.
    #[test]
    fn ita2_test_is_not_passed_by_chance() {
        let best = |b: &[u8]| {
            let mut m: Option<Score> = None;
            for byte_lsb_first in [true, false] {
                for bit1_first in [true, false] {
                    for start_bit in 0..5 {
                        for unshift_on_space in [false, true] {
                            let p = Packing {
                                byte_lsb_first,
                                bit1_first,
                                start_bit,
                                unshift_on_space,
                            };
                            let s = text_score(&ita2_decode(b, p));
                            if m.is_none_or(|m| s.total() > m.total()) {
                                m = Some(s);
                            }
                        }
                    }
                }
            }
            m.unwrap()
        };
        for n in [20usize, 32, 46, 64, 100, 250] {
            for i in 0..150 {
                let s = best(&random(n, n as u64 * 7919 + i));
                assert!(!ita2_reads(&s), "{n} bytes, {i}: {s:?}");
            }
        }
        assert!(ita2_reads(&best(&ita2_encode(LES_112_TEXT))));
        let short = "\r\nPOSITION 47-12N 008-30W AT 1800 UTC, WIND SW 25 KNOTS.\r\n";
        assert!(ita2_reads(&best(&ita2_encode(short))));
    }

    /// No packing of random bytes gives an LES header with its date and
    /// time, which alone makes a message ITA2.
    #[test]
    fn les_header_is_not_spelled_by_chance() {
        for n in [20usize, 46, 64, 100, 250] {
            for i in 0..600 {
                let b = random(n, n as u64 * 104_729 + i);
                for byte_lsb_first in [true, false] {
                    for bit1_first in [true, false] {
                        for start_bit in 0..5 {
                            for unshift_on_space in [false, true] {
                                let p = Packing {
                                    byte_lsb_first,
                                    bit1_first,
                                    start_bit,
                                    unshift_on_space,
                                };
                                let t = ita2_decode(&b, p);
                                assert!(les_header(&t).is_none(), "{n} bytes, {i}: {t:?}");
                            }
                        }
                    }
                }
            }
        }
        assert!(les_header("\nNL BURUM LES  3-DEC-2026 18:37:53 064217").is_some());
        // A date without its time is not enough.
        assert!(les_header("\nNL BURUM LES  3-DEC-2026 1").is_none());
    }

    #[test]
    fn random_entropy_is_below_eight_for_few_bytes() {
        assert!(
            (random_entropy(16) - 3.8).abs() < 0.15,
            "{}",
            random_entropy(16)
        );
        assert!(random_entropy(256) > 7.0 && random_entropy(256) < 7.4);
        assert!(random_entropy(4096) > 7.9);
    }
}
