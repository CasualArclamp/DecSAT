// made by CasualArclamp
//! FANS-1/A CPDLC: controllers' and pilots' messages by data link (RTCA
//! DO-219), carried in ACARS text (see [`crate::ats`]).
//!
//! The messages are ASN.1 in unaligned packed encoding (PER). The grammar is
//! a table, `cpdlc_schema.txt`, one line a type, made from libacars' source
//! by `scripts/cpdlc_schema.py`; one small decoder reads any message by it.

use std::collections::HashMap;
use std::sync::OnceLock;

use serde_json::{Map, Value, json};

static SCHEMA: &str = include_str!("cpdlc_schema.txt");

/// A line of the table.
#[derive(Debug)]
enum Type {
    /// A whole number from `low` to `high`, of `scale` `unit`s each.
    Int {
        low: i64,
        high: i64,
        scale: f64,
        unit: &'static str,
    },
    Enum(Vec<&'static str>),
    Bool,
    Null,
    /// Text of 7-bit characters, or of digits and spaces.
    Text {
        low: usize,
        high: usize,
        digits: bool,
    },
    Seq(Vec<Field>),
    Choice(Vec<Field>),
    Of {
        low: usize,
        high: usize,
        of: &'static str,
    },
    /// Another name for a type.
    Is(&'static str),
}

#[derive(Debug)]
struct Field {
    name: &'static str,
    optional: bool,
    ty: &'static str,
}

struct Schema {
    types: HashMap<&'static str, Type>,
    /// The messages in words: `uM19` "MAINTAIN [altitude]".
    words: HashMap<&'static str, &'static str>,
}

/// The table, read the first time it is needed. It is part of the program:
/// a line that does not read is a mistake in it, which the tests find.
fn schema() -> &'static Schema {
    // Rust note: `OnceLock` runs this once, whichever thread comes first.
    static READ: OnceLock<Schema> = OnceLock::new();
    READ.get_or_init(|| {
        let mut s = Schema {
            types: HashMap::from([("NULL", Type::Null)]),
            words: HashMap::new(),
        };
        for line in SCHEMA.lines().filter(|l| !l.starts_with('#')) {
            if let Some((id, words)) = line.strip_prefix("= ").and_then(|l| l.split_once(' ')) {
                s.words.insert(id, words);
                continue;
            }
            let parts: Vec<&'static str> = line.split(' ').collect();
            if let [name, kind, rest @ ..] = parts.as_slice()
                && let Some(ty) = read_type(kind, rest)
            {
                s.types.insert(name, ty);
            }
        }
        s
    })
}

fn read_type(kind: &str, rest: &[&'static str]) -> Option<Type> {
    let size = |k: usize| rest.get(k)?.parse().ok();
    let fields = || {
        rest.iter()
            .map(|f| {
                let (name, ty) = f.split_once(':')?;
                Some(Field {
                    name: name.trim_end_matches('?'),
                    optional: name.ends_with('?'),
                    ty,
                })
            })
            .collect::<Option<Vec<Field>>>()
    };
    Some(match kind {
        "int" => Type::Int {
            low: rest.first()?.parse().ok()?,
            high: rest.get(1)?.parse().ok()?,
            scale: rest.get(2).map_or(Some(1.0), |s| s.parse().ok())?,
            unit: rest.get(3).copied().unwrap_or(""),
        },
        "enum" => Type::Enum(rest.to_vec()),
        "bool" => Type::Bool,
        "ia5" | "digits" => Type::Text {
            low: size(0)?,
            high: size(1)?,
            digits: kind == "digits",
        },
        "seq" => Type::Seq(fields()?),
        "choice" => Type::Choice(fields()?),
        "of" => Type::Of {
            low: size(0)?,
            high: size(1)?,
            of: rest.get(2)?,
        },
        "is" => Type::Is(rest.first()?),
        _ => return None,
    })
}

/// The type a name stands for, and that type's own name.
fn resolve(mut name: &'static str) -> Option<(&'static str, &'static Type)> {
    loop {
        match schema().types.get(name)? {
            Type::Is(other) => name = other,
            ty => return Some((name, ty)),
        }
    }
}

/// A decoded value. `ty` is the type's own name, for those written in a way
/// of their own (times, latitudes).
#[derive(Debug, Clone, PartialEq)]
struct Node {
    ty: &'static str,
    of: Of,
}

#[derive(Debug, Clone, PartialEq)]
enum Of {
    Int(i64),
    Name(&'static str),
    Bool(bool),
    Null,
    Text(String),
    /// A sequence's fields that are there, or a choice's one.
    Fields(Vec<(&'static str, Node)>),
    List(Vec<Node>),
}

struct Bits<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn take(&mut self, n: u32) -> Option<u64> {
        let mut v = 0;
        for _ in 0..n {
            let byte = self.bytes.get(self.at / 8)?;
            v = v << 1 | u64::from(byte >> (7 - self.at % 8) & 1);
            self.at += 1;
        }
        Some(v)
    }

    /// A number from 0 to `most`, in the fewest bits that hold `most`.
    fn number(&mut self, most: u64) -> Option<u64> {
        self.take(u64::BITS - most.leading_zeros())
            .filter(|&v| v <= most)
    }

    fn count(&mut self, low: usize, high: usize) -> Option<usize> {
        Some(low + self.number((high - low) as u64)? as usize)
    }
}

/// Read a value of the type `name`; `None` when the bits run out or hold a
/// value the type does not allow.
fn read(b: &mut Bits, name: &'static str) -> Option<Node> {
    let (ty, t) = resolve(name)?;
    let of = match t {
        Type::Int { low, high, .. } => Of::Int(low + b.number((high - low) as u64)? as i64),
        Type::Enum(names) => Of::Name(names[b.number(names.len() as u64 - 1)? as usize]),
        Type::Bool => Of::Bool(b.take(1)? == 1),
        Type::Null => Of::Null,
        Type::Text { low, high, digits } => {
            let n = b.count(*low, *high)?;
            Of::Text(
                (0..n)
                    .map(|_| {
                        Some(if *digits {
                            // A space, then the digits.
                            char::from(b" 0123456789"[b.number(10)? as usize])
                        } else {
                            char::from(b.take(7)? as u8)
                        })
                    })
                    .collect::<Option<String>>()?,
            )
        }
        Type::Seq(fields) => {
            // First a bit for each field that may be left out.
            let mut there = Vec::with_capacity(fields.len());
            for f in fields {
                there.push(!f.optional || b.take(1)? == 1);
            }
            let mut out = Vec::new();
            for (f, _) in fields.iter().zip(there).filter(|(_, there)| *there) {
                out.push((f.name, read(b, f.ty)?));
            }
            Of::Fields(out)
        }
        Type::Choice(fields) => {
            let f = &fields[b.number(fields.len() as u64 - 1)? as usize];
            Of::Fields(vec![(f.name, read(b, f.ty)?)])
        }
        Type::Of { low, high, of } => {
            let n = b.count(*low, *high)?;
            Of::List((0..n).map(|_| read(b, of)).collect::<Option<_>>()?)
        }
        Type::Is(_) => return None,
    };
    Some(Node { ty, of })
}

impl Node {
    fn field(&self, name: &str) -> Option<&Node> {
        self.fields()
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, v)| v)
    }

    fn fields(&self) -> &[(&'static str, Node)] {
        match &self.of {
            Of::Fields(f) => f,
            _ => &[],
        }
    }

    fn is_a_form(&self) -> bool {
        matches!(schema().types.get(self.ty),
            Some(Type::Seq(f)) if f.iter().filter(|f| f.optional).count() > 3)
    }

    fn int(&self, name: &str) -> Option<i64> {
        match self.field(name)?.of {
            Of::Int(v) => Some(v),
            _ => None,
        }
    }

    /// `15:59`, `15:59:08`.
    fn clock(&self) -> Option<String> {
        let (h, m) = (self.int("hours")?, self.int("minutes")?);
        Some(match self.int("seconds") {
            Some(s) => format!("{h:02}:{m:02}:{s:02}"),
            None => format!("{h:02}:{m:02}"),
        })
    }

    /// A latitude's or longitude's degrees, tenths of minutes and side.
    fn angle(&self) -> Option<(i64, i64, &'static str)> {
        let (d, side) = match self.ty {
            "Latitude" => ("latitude_degrees", "latitude_direction"),
            "Longitude" => ("longitude_degrees", "longitude_direction"),
            _ => return None,
        };
        let Of::Name(side) = self.field(side)?.of else {
            return None;
        };
        Some((self.int(d)?, self.int("minutes_lat_lon").unwrap_or(0), side))
    }

    /// A transponder code's four digits.
    fn squawk(&self) -> Option<String> {
        let Of::List(digits) = &self.of else {
            return None;
        };
        (self.ty == "BeaconCode").then(|| digits.iter().map(Node::words).collect())
    }

    /// What goes after a field's name to say its unit.
    fn suffix(&self) -> &'static str {
        if self.angle().is_some() {
            return "_deg";
        }
        let Some(Type::Int { unit, .. }) = schema().types.get(self.ty) else {
            return "";
        };
        match *unit {
            "inHg" => "_inhg",
            "hPa" => "_hpa",
            "ft" => "_ft",
            "m" => "_m",
            "nm" => "_nm",
            "km" => "_km",
            "kHz" => "_khz",
            "MHz" => "_mhz",
            "min" => "_min",
            "deg" => "_deg",
            "kts" => "_kt",
            "km/h" => "_kmh",
            "ft/min" => "_fpm",
            "m/min" => "_mpm",
            "C" => "_c",
            "F" => "_f",
            _ => "",
        }
    }

    fn json(&self) -> Value {
        if let Some(s) = self.clock().or_else(|| self.squawk()) {
            return s.into();
        }
        if let Some((d, tenths, side)) = self.angle() {
            let v = d as f64 + tenths as f64 / 600.0;
            let v = (v * 1e5).round() / 1e5;
            return if matches!(side, "south" | "west") {
                -v
            } else {
                v
            }
            .into();
        }
        match &self.of {
            Of::Int(v) => match schema().types.get(self.ty) {
                // A division, so that 134600 of 0.001 is 134.6 exactly.
                Some(Type::Int { scale, .. }) if *scale < 1.0 => {
                    (*v as f64 / (1.0 / scale).round()).into()
                }
                Some(Type::Int { scale, .. }) => (v * *scale as i64).into(),
                _ => (*v).into(),
            },
            Of::Name(n) => (*n).into(),
            Of::Bool(v) => (*v).into(),
            Of::Null => Value::Null,
            Of::Text(t) => t.as_str().into(),
            Of::Fields(f) => Value::Object(
                f.iter()
                    .map(|(n, v)| (format!("{n}{}", v.suffix()), v.json()))
                    .collect::<Map<_, _>>(),
            ),
            Of::List(l) => l.iter().map(Node::json).collect(),
        }
    }

    /// The value as a controller would write it: "FL350", "134.600 MHz".
    fn words(&self) -> String {
        if let Some(s) = self.clock().or_else(|| self.squawk()) {
            return s;
        }
        if let Some((d, tenths, side)) = self.angle() {
            let side = side[..1].to_uppercase();
            let wide = if self.ty == "Latitude" { 2 } else { 3 };
            return format!("{d:0wide$}°{:04.1}'{side}", tenths as f64 / 10.0);
        }
        if self.ty == "Runway"
            && let (Some(n), Some(side)) = (self.int("runway_direction"), self.fields().last())
        {
            let side = match side.1.of {
                Of::Name("left") => "L",
                Of::Name("right") => "R",
                Of::Name("center") => "C",
                _ => "",
            };
            return format!("{n:02}{side}");
        }
        match &self.of {
            Of::Int(v) => {
                let Some(Type::Int { scale, unit, .. }) = schema().types.get(self.ty) else {
                    return v.to_string();
                };
                let places = (-scale.log10()).ceil().max(0.0) as usize;
                let n = format!("{:.places$}", *v as f64 * scale);
                match (self.ty, *unit) {
                    ("AltitudeFlightLevel", _) => format!("FL{v}"),
                    ("SpeedMach" | "SpeedMachLarge", _) => format!("Mach {n}"),
                    ("AltitudeQFE" | "AltitudeQFEMeters", u) => format!("{n} {u} QFE"),
                    ("AltitudeGNSSFeet" | "AltitudeGNSSMeters", u) => format!("{n} {u} GNSS"),
                    (_, "") => n,
                    (_, u) => format!("{n} {u}"),
                }
            }
            Of::Name(n) => n.replace('_', " "),
            Of::Bool(v) => if *v { "yes" } else { "no" }.into(),
            Of::Null => String::new(),
            Of::Text(t) => t.trim().to_string(),
            // A form with many blanks (a route clearance, a position report):
            // which are filled is not plain from the values.
            Of::Fields(f) if self.is_a_form() => f
                .iter()
                .map(|(n, v)| format!("{} {}", n.replace('_', " "), v.words()))
                .collect::<Vec<_>>()
                .join(", "),
            Of::Fields(f) => join(f.iter().map(|(_, v)| v), " "),
            Of::List(l) => join(l.iter(), ", "),
        }
    }
}

fn join<'a>(nodes: impl Iterator<Item = &'a Node>, between: &str) -> String {
    nodes
        .map(Node::words)
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(between)
}

/// A message element's words with its values in their places: "CONTACT
/// [icaounitname] [frequency]" is "CONTACT CZVR center 134.600 MHz".
fn fill(template: &str, value: &Node) -> String {
    let places = template.matches('[').count();
    // One place takes the whole value; more take its fields in turn, a
    // list among them (a speed and the next) one by one if they are short.
    let mut values: Vec<&Node> = match &value.of {
        Of::Fields(f) if places > 1 => f.iter().map(|(_, v)| v).collect(),
        Of::List(l) if places > 1 => l.iter().collect(),
        Of::Null => Vec::new(),
        _ => vec![value],
    };
    if values.len() < places {
        values = values
            .into_iter()
            .flat_map(|v| match &v.of {
                Of::List(l) => l.iter().collect(),
                _ => vec![v],
            })
            .collect();
    }
    let mut out = String::new();
    let mut rest = template;
    let mut values = values.into_iter();
    while let Some((before, (_, after))) = rest
        .split_once('[')
        .and_then(|(b, a)| Some((b, a.split_once(']')?)))
    {
        out += before;
        out += &values.next().map_or("(not given)".into(), Node::words);
        rest = after;
    }
    out += rest;
    // Nothing the message says is left out of its words.
    for v in values {
        out += &format!(" ({})", v.words());
    }
    out.trim().to_string()
}

/// A decoded message.
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    /// The sender's number for it, and that of the message it answers.
    pub id: i64,
    pub reply_to: Option<i64>,
    /// UTC, "15:59:08".
    pub time: Option<String>,
    pub elements: Vec<Element>,
}

/// One thing a message says; it may say up to five.
#[derive(Debug, Clone, PartialEq)]
pub struct Element {
    /// `uM117`, `dM6`: its number in the standard, from the ground (u) or
    /// the aircraft (d).
    pub id: &'static str,
    pub words: String,
    /// Its values; null when it has none.
    pub values: Value,
}

impl Message {
    pub fn json(&self) -> Value {
        json!({
            "msg_id": self.id,
            "reply_to_msg_id": self.reply_to,
            "timestamp": self.time,
            "elements": self.elements.iter().map(|e| json!({
                "id": e.id,
                "text": e.words,
                "values": e.values,
            })).collect::<Vec<_>>(),
        })
    }

    pub fn words(&self) -> String {
        let all: Vec<&str> = self.elements.iter().map(|e| e.words.as_str()).collect();
        all.join(". ")
    }
}

/// Read a message's octets; `None` if they are not one, whole.
pub fn decode(bytes: &[u8], from_aircraft: bool) -> Option<Message> {
    let mut b = Bits { bytes, at: 0 };
    let m = read(
        &mut b,
        if from_aircraft {
            "ATCDownlinkMessage"
        } else {
            "ATCUplinkMessage"
        },
    )?;
    // Only the last octet's spare bits may be left.
    if b.at.div_ceil(8) != bytes.len() {
        return None;
    }
    let Of::Fields(parts) = &m.of else {
        return None;
    };
    let [(_, header), (_, first), more @ ..] = parts.as_slice() else {
        return None;
    };
    let mut elements = vec![element(first)?];
    if let Some((
        _,
        Node {
            of: Of::List(l), ..
        },
    )) = more.first()
    {
        for e in l {
            elements.push(element(e)?);
        }
    }
    Some(Message {
        id: header.int("msg_identification_number")?,
        reply_to: header.int("msg_reference_number"),
        time: header.field("timestamp").and_then(Node::clock),
        elements,
    })
}

fn element(e: &Node) -> Option<Element> {
    let Of::Fields(f) = &e.of else {
        return None;
    };
    let (id, value) = f.first()?;
    // A value that is one number has its unit named, as a field's is.
    let values = match value.suffix() {
        "" => value.json(),
        unit => json!({ (format!("value{unit}")): value.json() }),
    };
    Some(Element {
        id,
        words: fill(schema().words.get(id).unwrap_or(&""), value),
        values,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(hex: &str) -> Vec<u8> {
        (0..hex.len() / 2)
            .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap())
            .collect()
    }

    /// Every line of the table is read, every type it names is there, and
    /// every message element has its words.
    #[test]
    fn the_table_is_whole() {
        let s = schema();
        let lines = SCHEMA.lines().filter(|l| !l.starts_with('#')).count();
        assert_eq!(s.types.len() - 1 + s.words.len(), lines);
        for (name, t) in &s.types {
            let named: Vec<&'static str> = match t {
                Type::Seq(f) | Type::Choice(f) => f.iter().map(|f| f.ty).collect(),
                Type::Of { of, .. } => vec![of],
                Type::Is(of) => vec![of],
                _ => vec![],
            };
            for n in named {
                assert!(resolve(n).is_some(), "{name}: {n}");
            }
        }
        for (list, n) in [
            ("ATCUplinkMsgElementId", 183),
            ("ATCDownlinkMsgElementId", 129),
        ] {
            let Some((_, Type::Choice(f))) = resolve(list) else {
                panic!("{list}")
            };
            assert_eq!(f.len(), n);
            for e in f {
                // A place in the words for every value, or for all in one.
                let words = s.words[e.name];
                assert_eq!(e.ty == "NULL", !words.contains('['), "{} {words}", e.name);
            }
        }
    }

    /// Messages received at 1545.303 MHz on 2026-11-19, as libacars reads
    /// them.
    #[test]
    fn messages_from_the_air() {
        let m = decode(&bytes("24BFB21D50ED56A4189800"), false).unwrap();
        assert_eq!((m.id, m.reply_to), (9, None));
        assert_eq!(m.time.as_deref(), Some("15:59:08"));
        assert_eq!(m.words(), "CONTACT CZVR center 134.600 MHz");
        assert_eq!(
            m.elements[0].values,
            json!({
                "icao_unit_name": {
                    "icao_facility_identification": { "icao_facility_designation": "CZVR" },
                    "icao_facility_function": "center",
                },
                "frequency": { "frequency_vhf_mhz": 134.6 },
            })
        );
        let m = decode(&bytes("22BFB8DE2B1624D9F3AA4F9C187F00"), false).unwrap();
        assert_eq!(m.words(), "MONITOR EDMONTON center 134.400 MHz");
        let m = decode(&bytes("223FB9A821DAAB30"), false).unwrap();
        assert_eq!(m.words(), "NEXT DATA AUTHORITY CZUL");
        let m = decode(
            &bytes("20BFB7AA4929C5A8826C1B082AD0992674B41122CC83650568332AC541527A066C1820"),
            false,
        );
        // Cut short, it is not read at all.
        assert_eq!(m, None);
        let m = decode(
            &bytes("20BFB7AA4929C5A8826C1B082AD0992674B41122CC83650568332AC541527A066C1820A71618"),
            false,
        )
        .unwrap();
        assert_eq!(m.words(), "SET MAX UPLINK DELAY VALUE TO 300 SEC");
        assert_eq!(m.elements[0].id, "uM169");
    }

    /// The other kinds of value, in a clearance made up for the test (read
    /// the same by libacars).
    #[test]
    fn values_read_as_words() {
        let node = |ty, of| Node { ty, of };
        let int = |ty, v| node(ty, Of::Int(v));
        assert_eq!(int("AltitudeFlightLevel", 350).words(), "FL350");
        assert_eq!(int("AltitudeQNH", 1250).words(), "12500 ft");
        assert_eq!(int("AltitudeQNH", 1250).json(), 12500);
        assert_eq!(int("SpeedMach", 84).words(), "Mach 0.84");
        assert_eq!(int("Frequencyvhf", 134_600).json(), 134.6);
        assert_eq!(int("TemperatureC", -56).words(), "-56 C");
        let west = node(
            "Longitude",
            Of::Fields(vec![
                ("longitude_degrees", int("LongitudeDegrees", 30)),
                ("minutes_lat_lon", int("MinutesLatLon", 155)),
                (
                    "longitude_direction",
                    node("LongitudeDirection", Of::Name("west")),
                ),
            ]),
        );
        assert_eq!(west.words(), "030°15.5'W");
        assert_eq!(west.json(), -30.25833);
        let runway = node(
            "Runway",
            Of::Fields(vec![
                ("runway_direction", int("RunwayDirection", 8)),
                (
                    "runway_configuration",
                    node("RunwayConfiguration", Of::Name("left")),
                ),
            ]),
        );
        assert_eq!(runway.words(), "08L");
        let two = node(
            "AltitudeAltitude",
            Of::List(vec![
                int("AltitudeFlightLevel", 310),
                int("AltitudeFlightLevel", 330),
            ]),
        );
        assert_eq!(
            fill("BLOCK [altitude] TO [altitude]", &two),
            "BLOCK FL310 TO FL330"
        );
    }

    /// Any octets at all are read or refused, without a panic.
    #[test]
    fn junk_is_refused() {
        let mut seed = 1u64;
        for k in 0..20_000 {
            let b: Vec<u8> = (0..k % 60)
                .map(|_| {
                    seed = seed
                        .wrapping_mul(6_364_136_223_846_793_005)
                        .wrapping_add(1_442_695_040_888_963_407);
                    (seed >> 40) as u8
                })
                .collect();
            if let Some(m) = decode(&b, k % 2 == 0) {
                assert!(!m.elements.is_empty() && !m.words().is_empty() && m.json().is_object());
            }
        }
    }
}
