// made by CasualArclamp
//! Air traffic services in ACARS text (ARINC 622): the wrapper with its
//! checksum, FANS-1/A CPDLC in it ([`crate::cpdlc`]), and the ground's ADS-C
//! requests. (An aircraft's ADS-C reports are read by DecAero.)
//!
//! `/OAKODYA.AT1.N783HA24BFB2…1FA6` is the ground station's address, what
//! the message is, seven characters of registration, its octets in hex and a
//! 16-bit checksum. A long message comes in several ACARS blocks.
//! Layouts after libacars (MIT, (C) Tomasz Lemiech).

use std::collections::HashMap;

use decaero_core::adsc::crc_622;
use serde_json::{Value, json};

/// What a wrapper's name says the message is.
const KINDS: [(&str, &str); 5] = [
    ("AT1", "message"),
    ("CR1", "connect request"),
    ("CC1", "connect confirm"),
    ("DR1", "disconnect request"),
    ("ADS", "ADS-C"),
];

/// A message found in ACARS text.
#[derive(Debug, Clone, PartialEq)]
pub struct Ats {
    /// The record's field it goes in: `cpdlc` or `ads_c`.
    pub field: &'static str,
    pub json: Value,
    /// It in words, for the log.
    pub words: String,
    pub checksum_ok: bool,
}

/// Where a wrapper starts in `text`: its name's place in [`KINDS`] and the
/// place of the address before it.
fn wrapper(text: &str) -> Option<(usize, usize)> {
    KINDS
        .iter()
        .enumerate()
        .filter_map(|(k, (name, _))| {
            let dot = text.find(&format!(".{name}"))?;
            let start = dot.checked_sub(7)?;
            let address = text.get(start..dot)?;
            address
                .bytes()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
                .then_some((k, start))
        })
        .min_by_key(|&(_, start)| start)
}

/// Read the message in a whole ACARS text, if it has one. The ADS-C of an
/// aircraft is not read here.
pub fn read(text: &str, from_aircraft: bool) -> Option<Ats> {
    let (k, start) = wrapper(text)?;
    let (kind, kind_name) = KINDS[k];
    let ads = kind == "ADS";
    if ads && from_aircraft {
        return None;
    }
    let facility = &text[start..start + 7];
    // The registration has a dot before it when it is short: that is the
    // dot after the name, or the name is followed by all seven characters.
    let body: String = text[start + 11..]
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    let registration = body.get(..7)?;
    let hex = body.get(7..)?;
    let octets: Vec<u8> = hex
        .as_bytes()
        .chunks(2)
        .map_while(|c| u8::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok())
        .collect();
    let (data, check) = octets.split_at_checked(octets.len().checked_sub(2)?)?;
    let mut checked = format!("{kind}{registration}").into_bytes();
    checked.extend_from_slice(data);
    // All of it hex, in pairs, and the checksum right.
    let checksum_ok = 2 * octets.len() == hex.len()
        && crc_622(&checked) == u16::from_be_bytes([check[0], check[1]]);
    let mut json = json!({
        "facility": facility,
        "registration": registration.trim_matches('.'),
        "checksum_ok": checksum_ok,
    });
    let mut add = |more: Value| {
        // Rust note: `extend` moves one map's fields into the other.
        if let (Some(o), Value::Object(m)) = (json.as_object_mut(), more) {
            o.extend(m);
        }
    };
    let said = if ads {
        let groups = checksum_ok.then(|| requests(data)).flatten();
        add(json!({
            "groups": groups.as_ref().map(|g| g.iter().map(Request::json).collect::<Vec<_>>()),
        }));
        groups.map(|g| g.iter().map(Request::words).collect::<Vec<_>>().join(". "))
    } else {
        add(json!({ "type": kind, "type_name": kind_name }));
        let m = checksum_ok
            .then(|| crate::cpdlc::decode(data, from_aircraft))
            .flatten();
        // A confirm or a disconnect may hold nothing.
        let empty = checksum_ok && data.is_empty();
        add(m.as_ref().map_or_else(
            || json!({ "elements": empty.then(Vec::<Value>::new) }),
            crate::cpdlc::Message::json,
        ));
        m.map(|m| m.words()).or(empty.then(String::new))
    };
    let said = match (&said, checksum_ok) {
        (Some(s), _) => s.clone(),
        (None, true) => "not decoded".into(),
        (None, false) => "bad checksum, not decoded".into(),
    };
    let what = match kind {
        "ADS" => "ADS-C",
        "AT1" => "CPDLC",
        _ => &format!("CPDLC {kind_name}"),
    };
    let way = if from_aircraft { "to" } else { "from" };
    Some(Ats {
        field: if ads { "ads_c" } else { "cpdlc" },
        json,
        words: format!("{what} {way} {facility}: {said}")
            .trim_end_matches([' ', ':'])
            .to_string(),
        checksum_ok,
    })
}

/// One thing the ground asks of an aircraft's ADS-C.
#[derive(Debug, Clone, PartialEq)]
enum Request {
    CancelAll,
    Cancel {
        contract: u8,
    },
    CancelEmergency {
        contract: u8,
    },
    Contract {
        /// "periodic", "event" or "emergency periodic".
        kind: &'static str,
        contract: u8,
        terms: Vec<Term>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Term {
    /// Seconds between reports; 0 is one report, now.
    Interval(u32),
    /// A group of data in every `n`th report.
    Data(&'static str, u8),
    /// Where the aircraft will be `minutes` from each `n`th report.
    Intent {
        every: u8,
        minutes: u8,
    },
    /// Report when: this far from the route, climbing or descending faster
    /// than this, outside these heights, at a waypoint.
    Lateral {
        nm: f64,
    },
    VerticalRate {
        fpm: i32,
    },
    Altitude {
        floor_ft: i32,
        ceiling_ft: i32,
    },
    Waypoint,
}

/// The requests in an uplink's octets; `None` if they do not all read.
fn requests(mut b: &[u8]) -> Option<Vec<Request>> {
    // Takes the first `N` octets off.
    fn take<const N: usize>(b: &mut &[u8]) -> Option<[u8; N]> {
        let (first, rest) = b.split_first_chunk::<N>()?;
        *b = rest;
        Some(*first)
    }
    let mut out = Vec::new();
    while !b.is_empty() {
        let [tag] = take(&mut b)?;
        if tag == 1 {
            out.push(Request::CancelAll);
            continue;
        }
        let [contract] = take(&mut b)?;
        let kind = match tag {
            2 => {
                out.push(Request::Cancel { contract });
                continue;
            }
            6 => {
                out.push(Request::CancelEmergency { contract });
                continue;
            }
            7 => "periodic",
            8 => "event",
            9 => "emergency periodic",
            _ => return None,
        };
        let mut terms = Vec::new();
        // The terms' tags start at 10, past the requests'.
        while let Some(&tag @ 10..) = b.first() {
            b = &b[1..];
            terms.push(match tag {
                10 => Term::Lateral {
                    nm: f64::from(take::<1>(&mut b)?[0]) / 8.0,
                },
                11 => {
                    let [v] = take(&mut b)?;
                    let step = [0, 1, 8, 64][usize::from(v >> 6)];
                    Term::Interval(step * (u32::from(v & 0x3f) + 1))
                }
                12..=17 => Term::Data(
                    [
                        "flight_id",
                        "predicted_route",
                        "earth_reference",
                        "air_reference",
                        "weather",
                        "airframe_id",
                    ][usize::from(tag - 12)],
                    take::<1>(&mut b)?[0],
                ),
                18 => Term::VerticalRate {
                    fpm: i32::from(take::<1>(&mut b)?[0] as i8) * 64,
                },
                19 => {
                    let [a, c, d, e] = take(&mut b)?;
                    let feet = |hi, lo| i32::from(i16::from_be_bytes([hi, lo])) * 4;
                    Term::Altitude {
                        ceiling_ft: feet(a, c),
                        floor_ft: feet(d, e),
                    }
                }
                20 => Term::Waypoint,
                21 => {
                    let [every, minutes] = take(&mut b)?;
                    Term::Intent { every, minutes }
                }
                _ => return None,
            });
        }
        out.push(Request::Contract {
            kind,
            contract,
            terms,
        });
    }
    Some(out)
}

impl Request {
    fn json(&self) -> Value {
        match self {
            Request::CancelAll => json!({ "group": "cancel_all_contracts" }),
            Request::Cancel { contract } => {
                json!({ "group": "cancel_contract", "contract": contract })
            }
            Request::CancelEmergency { contract } => {
                json!({ "group": "cancel_emergency_mode", "contract": contract })
            }
            Request::Contract {
                kind,
                contract,
                terms,
            } => {
                let mut v = json!({
                    "group": format!("{}_contract_request", kind.replace(' ', "_")),
                    "contract": contract,
                });
                let (mut data, mut when) = (Vec::new(), Vec::new());
                for t in terms {
                    match t {
                        Term::Interval(s) => v["report_every_s"] = json!(s),
                        Term::Data(name, n) => {
                            data.push(json!({ "data": name, "in_every_nth_report": n }));
                        }
                        Term::Intent { every, minutes } => data.push(json!({
                            "data": "aircraft_intent",
                            "in_every_nth_report": every,
                            "minutes_ahead": minutes,
                        })),
                        Term::Lateral { nm } => {
                            when.push(json!({ "event": "off_route", "more_than_nm": nm }));
                        }
                        Term::VerticalRate { fpm } => when.push(json!({
                            "event": if *fpm < 0 { "descending" } else { "climbing" },
                            "faster_than_fpm": fpm.abs(),
                        })),
                        Term::Altitude {
                            floor_ft,
                            ceiling_ft,
                        } => when.push(json!({
                            "event": "altitude_out_of_range",
                            "below_ft": floor_ft,
                            "above_ft": ceiling_ft,
                        })),
                        Term::Waypoint => when.push(json!({ "event": "waypoint_change" })),
                    }
                }
                if !data.is_empty() {
                    v["include"] = data.into();
                }
                if !when.is_empty() {
                    v["report_when"] = when.into();
                }
                v
            }
        }
    }

    fn words(&self) -> String {
        let (kind, contract, terms) = match self {
            Request::CancelAll => return "cancel all contracts".into(),
            Request::Cancel { contract } => return format!("cancel contract {contract}"),
            Request::CancelEmergency { contract } => {
                return format!("cancel emergency mode, contract {contract}");
            }
            Request::Contract {
                kind,
                contract,
                terms,
            } => (kind, contract, terms),
        };
        let mut out = format!("{kind} contract {contract}");
        for t in terms {
            out += &match t {
                Term::Interval(0) => ", one report now".to_string(),
                Term::Interval(s) => format!(", report every {s} s"),
                Term::Data(name, n) => {
                    let name = name.replace('_', " ");
                    match n {
                        1 => format!(", with {name}"),
                        n => format!(", with {name} in one report of {n}"),
                    }
                }
                Term::Intent { minutes, .. } => format!(", with intent {minutes} min ahead"),
                Term::Lateral { nm } => format!(", report when over {nm} nm off route"),
                Term::VerticalRate { fpm } if *fpm < 0 => {
                    format!(", when descending faster than {} ft/min", fpm.abs())
                }
                Term::VerticalRate { fpm } => {
                    format!(", when climbing faster than {fpm} ft/min")
                }
                Term::Altitude {
                    floor_ft,
                    ceiling_ft,
                } => format!(", when outside {floor_ft} to {ceiling_ft} ft"),
                Term::Waypoint => ", at each waypoint".into(),
            };
        }
        out
    }
}

/// How long a message's next block may take, s.
const BLOCK_WAIT_S: f64 = 300.0;

/// Puts messages of more than one ACARS block together. Whether the blocks
/// were the right ones, the checksum tells.
#[derive(Debug, Default)]
pub struct Blocks {
    open: HashMap<Key, Open>,
}

/// The aircraft, the label and the direction.
type Key = (u32, String, bool);

#[derive(Debug)]
struct Open {
    text: String,
    blocks: u32,
    last_id: char,
    at_s: f64,
}

/// One ACARS block.
pub struct Block<'a> {
    pub aes: u32,
    pub from_aircraft: bool,
    pub label: &'a str,
    pub id: char,
    pub more: bool,
    pub text: &'a str,
    pub seconds: f64,
}

impl Blocks {
    /// Give every ACARS block; returns the message and its blocks once the
    /// last has come. `text` is the whole of it.
    pub fn push(&mut self, b: &Block) -> Option<(String, u32)> {
        self.open
            .retain(|_, o| (0.0..=BLOCK_WAIT_S).contains(&(b.seconds - o.at_s)));
        let key = (b.aes, b.label.to_string(), b.from_aircraft);
        // A wrapper is the start of a message, whatever was open.
        if wrapper(b.text).is_some() {
            if !b.more {
                self.open.remove(&key);
                return Some((b.text.to_string(), 1));
            }
            self.open.insert(
                key,
                Open {
                    text: b.text.to_string(),
                    blocks: 1,
                    last_id: b.id,
                    at_s: b.seconds,
                },
            );
            return None;
        }
        let o = self.open.get_mut(&key)?;
        // Sent again: it was not acknowledged in time.
        if o.last_id != b.id {
            o.text += continuation(b.text, b.from_aircraft);
            o.blocks += 1;
            o.last_id = b.id;
            o.at_s = b.seconds;
        }
        if b.more {
            return None;
        }
        self.open.remove(&key).map(|o| (o.text, o.blocks))
    }
}

/// A later block's text without the heading each block repeats: an
/// aircraft's message number and flight (`F58BNZ0124`), and the on-board
/// system's name on label H1 (`- #MD` up, `#M1B` down).
fn continuation(text: &str, from_aircraft: bool) -> &str {
    let text = if from_aircraft {
        text.get(10..).unwrap_or("")
    } else {
        text.strip_prefix("- ").unwrap_or(text)
    };
    match text.strip_prefix('#') {
        Some(t) if from_aircraft => t.get(3..).unwrap_or(""),
        Some(t) => t.get(2..).unwrap_or(""),
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ADS-C requests received at 1545.303 MHz on 2026-11-19, as libacars
    /// reads them.
    #[test]
    fn ads_c_requests_from_the_air() {
        let a = read("/YQXD2YA.ADS.A6-BNI07010BA50D010F011001A3B5", false).unwrap();
        assert!(a.checksum_ok);
        assert_eq!(a.field, "ads_c");
        assert_eq!(a.json["facility"], "YQXD2YA");
        assert_eq!(
            a.json["groups"],
            json!([{
                "group": "periodic_contract_request", "contract": 1, "report_every_s": 304,
                "include": [
                    { "data": "predicted_route", "in_every_nth_report": 1 },
                    { "data": "air_reference", "in_every_nth_report": 1 },
                    { "data": "weather", "in_every_nth_report": 1 },
                ],
            }])
        );
        let a = read("/YQXE2YA.ADS.JY-BAH08040A1812B11326C5251C1411CD", false).unwrap();
        assert_eq!(
            a.json["groups"][0]["report_when"],
            json!([
                { "event": "off_route", "more_than_nm": 3.0 },
                { "event": "descending", "faster_than_fpm": 5056 },
                { "event": "altitude_out_of_range", "below_ft": 38000, "above_ft": 39700 },
                { "event": "waypoint_change" },
            ])
        );
        assert_eq!(
            a.words,
            "ADS-C from YQXE2YA: event contract 4, report when over 3 nm off route, when \
             descending faster than 5056 ft/min, when outside 38000 to 39700 ft, at each waypoint"
        );
        let a = read("/REKCAYA.ADS.PH-BQM0189E9", false).unwrap();
        assert_eq!(a.words, "ADS-C from REKCAYA: cancel all contracts");
        let a = read("/PIKCPYA.ADS.N815AM07050B000D010E012AEA\r\n", false).unwrap();
        assert!(a.words.contains("one report now"), "{}", a.words);
    }

    #[test]
    fn cpdlc_from_the_air() {
        let a = read("/OAKODYA.AT1.N783HA24BFB21D50ED56A41898001FA6\r\n", false).unwrap();
        assert_eq!(a.field, "cpdlc");
        assert_eq!(a.json["registration"], "N783HA");
        assert_eq!(a.json["timestamp"], "15:59:08");
        assert_eq!(a.json["elements"][0]["id"], "uM117");
        assert_eq!(
            a.words,
            "CPDLC from OAKODYA: CONTACT CZVR center 134.600 MHz"
        );
        // On label H1 the wrapper comes after the system's name.
        let a = read("- #MD/AA YULE2YA.CR1.56070S203FAE68E1DAAB30B86B\r\n", false).unwrap();
        assert_eq!(a.json["type_name"], "connect request");
        assert_eq!(a.json["facility"], "YULE2YA");
    }

    /// A damaged message is named but not read.
    #[test]
    fn a_bad_checksum_is_not_decoded() {
        for text in [
            "/OAKODYA.AT1.N783HA24BFB21D50ED56A41898001FA7",
            "/OAKODYA.AT1.N783HA24BFB21D50ED56A41898001F",
            "/OAKODYA.AT1.N783HA24BFB21D50ED56A41898001FA6A",
            "/OAKODYA.AT1.N783HAXYZ24BFB21D50ED56",
        ] {
            let Some(a) = read(text, false) else { continue };
            assert!(!a.checksum_ok, "{text}");
            assert_eq!(a.json["elements"], Value::Null);
            assert!(a.words.ends_with("bad checksum, not decoded"));
        }
        assert_eq!(read("METAR KAPF 191553Z", false), None);
        assert_eq!(read(".AT1.", false), None);
        // Not ASCII, cut anywhere: no panic.
        assert_eq!(read("é/ÖAKODYA.AT1.N7é", false), None);
    }

    /// Two blocks, the first sent twice; then one lost, which the checksum
    /// finds.
    #[test]
    fn blocks_are_joined() {
        let whole = "/PIKCPYA.AT1.N844FD20BFB7AA4929C5A8826C1B082AD0992674B41122CC83650568332AC541527A066C1820A716186877";
        let (one, two) = whole.split_at(60);
        let mut b = Blocks::default();
        let mut push = |id, more, text: &str, seconds| {
            b.push(&Block {
                aes: 1,
                from_aircraft: false,
                label: "AA",
                id,
                more,
                text,
                seconds,
            })
        };
        assert_eq!(push('A', true, one, 0.0), None);
        assert_eq!(push('A', true, one, 5.0), None);
        let (text, n) = push('B', false, two, 9.0).unwrap();
        assert_eq!((text.as_str(), n), (whole, 2));
        assert!(read(&text, false).unwrap().checksum_ok);
        let (one, rest) = whole.split_at(40);
        assert_eq!(push('C', true, one, 20.0), None);
        let (text, _) = push('E', false, &rest[20..], 25.0).unwrap();
        assert!(!read(&text, false).unwrap().checksum_ok);
        // A block of nothing open, and one too late.
        assert_eq!(push('F', false, two, 30.0), None);
        assert_eq!(push('G', true, one, 40.0), None);
        assert_eq!(push('H', false, rest, 400.0), None);
    }

    #[test]
    fn later_blocks_lose_their_heading() {
        assert_eq!(continuation("- #MDA1B2", false), "A1B2");
        assert_eq!(continuation("A1B2", false), "A1B2");
        assert_eq!(continuation("F58BNZ0124A1B2", true), "A1B2");
        assert_eq!(continuation("F58BNZ0124#M1BA1B2", true), "A1B2");
        assert_eq!(continuation("short", true), "");
    }

    /// A registration of seven characters has no dot before it.
    #[test]
    fn a_full_length_registration_reads() {
        let wrap = |kind: &str, registration: &str, hex: &str, data: &[u8]| {
            let mut checked = format!("{kind}{registration}").into_bytes();
            checked.extend_from_slice(data);
            let crc = crc_622(&checked);
            format!("/OAKODYA.{kind}{registration}{hex}{crc:04X}")
        };
        for (registration, plain) in [(".N783HA", "N783HA"), ("B-18901", "B-18901")] {
            let a = read(&wrap("ADS", registration, "01", &[1]), false).unwrap();
            assert!(a.checksum_ok);
            assert_eq!(a.json["registration"], plain);
            assert_eq!(a.words, "ADS-C from OAKODYA: cancel all contracts");
            let a = read(&wrap("DR1", registration, "", &[]), false).unwrap();
            assert!(a.checksum_ok);
            assert_eq!(a.json["type_name"], "disconnect request");
        }
    }
}
