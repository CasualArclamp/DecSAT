// made by CasualArclamp
//! What an Inmarsat Classic Aero channel carried, as JSON records: one for
//! each signal unit, ACARS message, piece of user data and burst, with its
//! fields named. Record writes them a line each (`….jsonl`).
//!
//! A field is given only where its layout is known (DecAero's, after JAERO
//! and ICAO Annex 10). The bytes are always there, whatever the fields say.

use decaero_core::adsc;
use decaero_core::pframe::SU_BYTES;
use decaero_core::rtframe::{self, R_BYTES};
use decaero_core::su::{self, Acars, Meaning};
use decaero_engine::channel::{Event, Kind};
use decsat_stdc::packet::hex;
use serde_json::{Map, Value, json};

use crate::ats::Ats;

/// The octets of a signal unit before its checksum.
const UNIT_OCTETS: usize = SU_BYTES - 2;

/// The channel a record came from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Source {
    /// `None`: not known yet.
    pub kind: Option<Kind>,
    /// A C channel's bit rate, once known.
    pub c_bit_rate: Option<u32>,
}

impl Source {
    fn bit_rate(self) -> Option<u32> {
        match self.kind? {
            Kind::P(r) | Kind::Rt(r) => Some(r),
            Kind::C => self.c_bit_rate,
            _ => None,
        }
    }

    fn channel(self) -> Option<&'static str> {
        match self.kind? {
            Kind::P(_) => Some("P"),
            Kind::Rt(_) => Some("R/T"),
            Kind::C => Some("C"),
            _ => None,
        }
    }

    /// Who sent it. A C channel is one carrier each way, and which of the
    /// two this is the receiver does not say.
    fn direction(self) -> Option<&'static str> {
        match self.kind? {
            Kind::P(_) => Some("to_aircraft"),
            Kind::Rt(_) => Some("from_aircraft"),
            _ => None,
        }
    }
}

/// An event as a JSON record; `None` for one that has none: voice, and a
/// voice channel's assignment, whose signal unit is a record already.
/// `aes`, `ges` and `line` (the event in words) are the log line's; `ats`
/// is the air traffic message an ACARS message holds or completes, and the
/// ACARS blocks it took.
pub fn event_record(
    ev: &Event,
    from: Source,
    aes: Option<u32>,
    ges: Option<u8>,
    line: &str,
    ats: Option<&(Ats, u32)>,
) -> Option<Value> {
    let (record, seconds, body) = match ev {
        Event::Unit {
            seconds,
            bytes,
            name,
            kind,
            ..
        } => (
            "signal_unit",
            *seconds,
            json!({
                "type": bytes[0],
                "name": name,
                "bytes": hex(&bytes[..UNIT_OCTETS]),
                "fields": unit_fields(bytes, *kind == Kind::C),
            }),
        ),
        Event::Acars {
            seconds,
            link,
            acars,
            ..
        } => {
            let mut body = acars_fields(acars, link.from_aircraft);
            body.insert("q_no".into(), link.q_no.into());
            body.insert("ref_no".into(), link.ref_no.into());
            body.insert("cpdlc".into(), Value::Null);
            if let Some((ats, blocks)) = ats {
                let mut v = ats.json.clone();
                v["acars_blocks"] = (*blocks).into();
                body.insert(ats.field.into(), v);
            }
            ("acars", *seconds, Value::Object(body))
        }
        Event::Data { seconds, bytes, .. } => (
            "user_data",
            *seconds,
            json!({ "octets": bytes.len(), "bytes": hex(bytes) }),
        ),
        Event::Log {
            seconds,
            title,
            text,
            ..
        } => {
            let (record, body) = log_fields(title, text);
            (record, *seconds, body)
        }
        Event::Assignment { .. }
        | Event::Voice { .. }
        | Event::RawVoice { .. }
        | Event::Found { .. }
        | Event::Closed { .. } => return None,
    };
    // A channel's announcement names its station, which the log line has in
    // its words only.
    let ges = ges.or_else(|| match ev {
        Event::Unit { bytes, kind, .. } if *kind != Kind::C => match su::p_meaning(bytes) {
            Meaning::Channel { ges, .. } => Some(ges),
            _ => None,
        },
        _ => None,
    });
    let mut v = json!({
        "record": record,
        "seconds": round(seconds, 3),
        "channel": from.channel(),
        "bit_rate": from.bit_rate(),
        "direction": from.direction(),
        "aes": aes.map(|a| format!("{a:06X}")),
        "ges": ges.map(|g| format!("{g:02X}")),
        "line": line,
    });
    // Rust note: `extend` moves the body's fields into the record's map.
    if let (Some(o), Value::Object(b)) = (v.as_object_mut(), body) {
        o.extend(b);
    }
    Some(v)
}

/// `v` to `places` decimals: 1545.1025, not 1545.1025000000002.
fn round(v: f64, places: i32) -> f64 {
    let k = 10f64.powi(places);
    (v * k).round() / k
}

/// What is known of a signal unit's fields; empty when nothing is. A C
/// channel's units (`c`) share only the call progress layout.
fn unit_fields(b: &[u8; SU_BYTES], c: bool) -> Value {
    if let Some(p) = su::call_progress(b) {
        return json!({
            "q_no": p.q_no,
            "priority": named(p.priority()),
            "call_ref": p.call_ref,
            "call_from": call_from(p.from_ground()),
            "report": p.report,
            "report_name": named(p.report_name()),
            "power_change_db": p.eirp_db,
            "cause": p.cause.map(|c| json!({
                "location": c.location,
                "class": c.class,
                "value": c.value,
            })),
        });
    }
    if c {
        return json!({});
    }
    if let Some(a) = su::announcement(b) {
        return json!({
            "q_no": a.q_no,
            "call_ref": a.call_ref,
            "call_from": call_from(a.call_ref >= 8),
            "service": a.service,
            "service_name": a.describe(),
            "data_call": a.is_data(),
        });
    }
    match su::p_meaning(b) {
        Meaning::Assignment(a) => json!({
            "service": match a.kind {
                0x31 => "distress",
                0x32 => "flight safety",
                0x33 => "other safety",
                _ => "non-safety",
            },
            "aircraft_receive_mhz": round(a.rx_mhz, 4),
            "aircraft_transmit_mhz": round(a.tx_mhz, 4),
            "spot_beam": a.spot_beam,
        }),
        Meaning::Channel {
            mhz,
            bit_rate,
            spot_beam,
            ..
        } => json!({
            "frequency_mhz": round(mhz, 4),
            "bit_rate": (bit_rate > 0).then_some(bit_rate),
            "spot_beam": spot_beam,
        }),
        Meaning::Satellite {
            id,
            longitude,
            psmc_mhz,
        } => json!({
            "satellite_id": id,
            "longitude_east_deg": longitude,
            // A satellite with one channel has 0 for the second.
            "psmc_mhz": psmc_mhz
                .iter()
                .filter(|&&f| f > 0.0)
                .map(|&f| round(f, 4))
                .collect::<Vec<_>>(),
        }),
        // User data's first unit (see `su::Reassembler`).
        _ if b[0] == 0x71 => json!({
            "q_no": b[5] >> 4,
            "ref_no": b[5] & 0x0f,
            "following_units": b[6] & 0x3f,
            "octets_in_last_unit": b[7] >> 4,
        }),
        _ => json!({}),
    }
}

/// A name, or null for the empty one DecAero gives a value it has none for.
fn named(s: &str) -> Option<&str> {
    (!s.is_empty()).then_some(s)
}

fn call_from(ground: bool) -> &'static str {
    if ground { "ground" } else { "aircraft" }
}

fn acars_fields(a: &Acars, from_aircraft: bool) -> Map<String, Value> {
    // Only an aircraft's text has the flight, and may hold an ADS-C report.
    let down = from_aircraft.then(|| adsc::parse(&a.text));
    let v = json!({
        "registration": a.registration,
        "mode": a.mode.to_string(),
        "label": a.label,
        "label_name": label_name(&a.label),
        "block_id": printable(a.block_id),
        // NAK here is "nothing acknowledged".
        "acknowledges_block": printable(a.ack),
        "more_to_come": a.more,
        "parity_ok": a.parity_ok,
        "text": a.text,
        "flight": down.as_ref().and_then(|d| d.flight.clone()),
        "ads_c": down.as_ref().filter(|d| !d.groups.is_empty()).map(|d| json!({
            "registration": d.registration,
            "truncated": d.truncated,
            "groups": d.groups.iter().map(ads_group).collect::<Vec<_>>(),
        })),
    });
    match v {
        Value::Object(o) => o,
        _ => Map::new(),
    }
}

/// A character, or null for a control character.
fn printable(c: char) -> Option<String> {
    (!c.is_control()).then(|| c.to_string())
}

/// The commonest ACARS labels in words (ARINC 618 and 620). Most labels are
/// each airline's own: those have no name.
fn label_name(label: &str) -> Option<&'static str> {
    Some(match label {
        "_d" => "no information (acknowledgement or poll)",
        "H1" => "message to or from an on-board system",
        "Q0" => "link test",
        "SA" => "media advisory",
        "C1" => "message to the cockpit printer",
        "A3" => "departure clearance",
        "B3" => "departure clearance request",
        "A6" => "ADS-C request",
        "B6" => "ADS-C report",
        "A9" => "ATIS",
        "B9" => "ATIS request",
        "AA" => "CPDLC message to the aircraft",
        "BA" => "CPDLC message from the aircraft",
        _ => return None,
    })
}

fn ads_group(g: &adsc::Group) -> Value {
    use adsc::Group;
    let deg = |v: f64| round(v, 5);
    let turn = |v: Option<f64>| v.map(|t| round(t, 1));
    match g {
        Group::Position {
            tag,
            latitude,
            longitude,
            altitude_ft,
            past_hour_s,
            fom,
        } => json!({
            "group": "position",
            "reason": match tag {
                9 => "emergency",
                10 => "lateral deviation",
                18 => "vertical rate change",
                19 => "altitude range",
                20 => "waypoint change",
                _ => "periodic or on demand",
            },
            "latitude_deg": deg(*latitude),
            "longitude_deg": deg(*longitude),
            "altitude_ft": altitude_ft,
            "seconds_past_hour": past_hour_s,
            "figure_of_merit": fom,
        }),
        Group::EarthReference {
            true_track,
            ground_speed_kt,
            vertical_fpm,
        } => json!({
            "group": "earth_reference",
            "true_track_deg": turn(*true_track),
            "ground_speed_kt": ground_speed_kt,
            "vertical_rate_fpm": vertical_fpm,
        }),
        Group::AirReference {
            true_heading,
            mach,
            vertical_fpm,
        } => json!({
            "group": "air_reference",
            "true_heading_deg": turn(*true_heading),
            "mach": round(*mach, 4),
            "vertical_rate_fpm": vertical_fpm,
        }),
        Group::Weather {
            wind_kt,
            wind_from,
            temperature_c,
        } => json!({
            "group": "weather",
            "wind_speed_kt": wind_kt,
            "wind_from_deg": turn(*wind_from),
            "temperature_c": temperature_c,
        }),
        Group::FlightId(id) => json!({ "group": "flight_id", "flight": id }),
        Group::Waypoint {
            fixed_intent,
            latitude,
            longitude,
            altitude_ft,
            eta_s,
        } => json!({
            "group": if *fixed_intent { "fixed_intent" } else { "next_waypoint" },
            "latitude_deg": deg(*latitude),
            "longitude_deg": deg(*longitude),
            "altitude_ft": altitude_ft,
            "seconds_to_go": eta_s,
        }),
        Group::IntermediateIntent {
            distance_nm,
            true_track,
            altitude_ft,
            time_s,
        } => json!({
            "group": "intermediate_intent",
            "distance_nm": distance_nm,
            "true_track_deg": turn(*true_track),
            "altitude_ft": altitude_ft,
            "seconds_to_go": time_s,
        }),
        Group::Acknowledge { contract } => {
            json!({ "group": "acknowledge", "contract": contract })
        }
        Group::NegativeAcknowledge { contract, reason } => json!({
            "group": "negative_acknowledge",
            "contract": contract,
            "reason": reason,
        }),
        Group::Other(name) => json!({ "group": "other", "name": name }),
    }
}

/// DecAero's lines for bursts and for the receiver itself: the record's name
/// and its fields. They come as words only, so the figures are read back
/// from those (a burst's text is its octets, if an R burst, then its
/// quality). What does not read as a burst is a `note`.
fn log_fields(title: &str, text: &str) -> (&'static str, Value) {
    let quality = text.lines().last().unwrap_or_default();
    let figure = |before: &str| -> Option<f64> {
        let rest = &quality[quality.find(before)? + before.len()..];
        rest.split([' ', ',']).next()?.parse().ok()
    };
    let (es_n0, ber) = (figure("Es/N0 "), figure("pre-FEC BER "));
    if title.starts_with("R burst") {
        let octets: Vec<u8> = text
            .lines()
            .next()
            .unwrap_or_default()
            .split(' ')
            .map_while(|x| u8::from_str_radix(x, 16).ok())
            .collect();
        if let Ok(unit) = <[u8; R_BYTES]>::try_from(octets) {
            let data = rtframe::r_data(&unit);
            return (
                "burst",
                json!({
                    "burst": "R",
                    "es_n0_db": es_n0,
                    "pre_fec_ber": ber,
                    // Signalling has a type; user data has its place among
                    // the bursts of one message.
                    "type": data.is_none().then_some(unit[2]),
                    "name": if data.is_some() { "user data" } else { rtframe::r_name(unit[2]) },
                    "bytes": hex(&unit),
                    "fields": data.map_or_else(|| json!({}), |d| json!({
                        "q_no": d.q_no,
                        "ref_no": d.ref_no,
                        "part": d.index + 1,
                        "parts": d.total,
                        "octets": d.octets,
                    })),
                }),
            );
        }
    }
    if let Some(units) = title.strip_prefix("T burst: ") {
        let mut n = units.split(' ').filter_map(|w| w.parse::<u32>().ok());
        return (
            "burst",
            json!({
                "burst": "T",
                "es_n0_db": es_n0,
                "pre_fec_ber": ber,
                "units_good": n.next(),
                "units": n.next(),
            }),
        );
    }
    ("note", json!({ "name": title, "detail": text }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use decaero_engine::feed::Link;

    const P600: Source = Source {
        kind: Some(Kind::P(600)),
        c_bit_rate: None,
    };
    const RT: Source = Source {
        kind: Some(Kind::Rt(1200)),
        c_bit_rate: None,
    };

    fn unit(octets: &[u8], kind: Kind) -> Value {
        let mut bytes = [0u8; SU_BYTES];
        bytes[..octets.len()].copy_from_slice(octets);
        let ev = Event::Unit {
            channel: 1,
            kind,
            seconds: 1.200_04,
            bytes,
            name: su::p_name(bytes[0]),
        };
        let from = Source {
            kind: Some(kind),
            c_bit_rate: None,
        };
        event_record(&ev, from, Some(0x040062), Some(0xD0), "words", None).unwrap()
    }

    fn acars(text: &str, label: &str, from_aircraft: bool) -> Event {
        Event::Acars {
            channel: 1,
            seconds: 2.0,
            link: Link {
                aes: 0xA9C1F2,
                ges: 0x82,
                q_no: 7,
                ref_no: 3,
                from_aircraft,
            },
            acars: Acars {
                mode: '2',
                registration: "N705DN".into(),
                ack: '\x15',
                label: label.into(),
                block_id: '4',
                text: text.into(),
                more: false,
                parity_ok: true,
            },
        }
    }

    /// Every unit has who, where, its name and bytes; a type whose layout is
    /// not known has empty fields, not guesses.
    #[test]
    fn a_unit_without_a_known_layout_keeps_its_bytes() {
        let v = unit(&[0x62, 0x04, 0x00, 0x62, 0xD0, 0x75, 0x0E], Kind::P(600));
        assert_eq!(
            v,
            json!({
                "record": "signal_unit", "seconds": 1.2, "channel": "P",
                "bit_rate": 600, "direction": "to_aircraft", "aes": "040062",
                "ges": "D0", "line": "words", "type": 0x62, "name": "acknowledge",
                "bytes": "62 04 00 62 D0 75 0E 00 00 00", "fields": {},
            })
        );
    }

    #[test]
    fn unit_fields_are_named() {
        let f = |o: &[u8]| unit(o, Kind::P(600))["fields"].clone();
        assert_eq!(
            f(&[0x34, 0x7C, 0x4A, 0x21, 0x82, 0, 0x33, 0x55, 0x33, 0x55]),
            json!({ "service": "non-safety", "aircraft_receive_mhz": 1542.8525,
                    "aircraft_transmit_mhz": 1644.3525, "spot_beam": false })
        );
        assert_eq!(
            f(&[0x71, 0xAB, 0x0E, 0xC8, 0xD0, 0x73, 0x10 | 2, 0x50]),
            json!({ "q_no": 7, "ref_no": 3, "following_units": 0x12, "octets_in_last_unit": 5 })
        );
        assert_eq!(
            f(&[0x20, 0x89, 0x63, 0xE6, 0x90, 0xD9, 0x52, 0xF0]),
            json!({ "q_no": 13, "call_ref": 9, "call_from": "ground", "service": 2,
                    "service_name": "fax (Group 3)", "data_call": true })
        );
        // One satellite channel, not two; a bit rate not known is null.
        let sat = f(&[0x0C, 0x01, 0x02, 0x10, 0, 56, 0x33, 0x55, 0, 0]);
        assert_eq!(sat["longitude_east_deg"], 84.0);
        assert_eq!(sat["psmc_mhz"], json!([1542.8525]));
        let ch = f(&[0x40, 0, 0, 0, 0xD0, 0, 0, 0x80, 0xB3, 0x55]);
        assert_eq!(ch["bit_rate"], Value::Null);
        assert_eq!(ch["spot_beam"], true);
    }

    /// The station a channel's announcement names, not in its log line's
    /// `ges`.
    #[test]
    fn a_channel_announcement_names_its_station() {
        let mut bytes = [0u8; SU_BYTES];
        bytes[..10].copy_from_slice(&[0x40, 0xE4, 0x8A, 0xD4, 0x43, 0xD7, 0x41, 1, 0x36, 0xBC]);
        let ev = Event::Unit {
            channel: 1,
            kind: Kind::P(600),
            seconds: 0.0,
            bytes,
            name: "P/R channel control",
        };
        let v = event_record(&ev, P600, None, None, "", None).unwrap();
        assert_eq!(v["ges"], "43");
        assert_eq!(v["fields"]["frequency_mhz"], 1545.03);
    }

    /// A C channel's units use the P channel's type numbers for other
    /// things: only the call progress is read.
    #[test]
    fn c_channel_units() {
        let v = unit(&[0x30, 0x89, 0x63, 0xE6, 0x90, 0xD9, 0xE1], Kind::C);
        assert_eq!(v["channel"], "C");
        assert_eq!(v["bit_rate"], Value::Null);
        assert_eq!(v["fields"]["report_name"], "status");
        assert_eq!(v["fields"]["power_change_db"], -2);
        assert_eq!(v["fields"]["priority"], "general");
        let v = unit(&[0x34, 0x7C, 0x4A, 0x21, 0x82, 0, 0x33, 0x55], Kind::C);
        assert_eq!(v["fields"], json!({}));
    }

    #[test]
    fn an_acars_message() {
        let v = event_record(
            &acars("LINE 1\r\n", "_d", false),
            P600,
            None,
            None,
            "",
            None,
        )
        .unwrap();
        assert_eq!(v["record"], "acars");
        assert_eq!(v["registration"], "N705DN");
        assert_eq!(v["label_name"], "no information (acknowledgement or poll)");
        assert_eq!(v["acknowledges_block"], Value::Null);
        assert_eq!(v["text"], "LINE 1\r\n");
        assert_eq!((&v["q_no"], &v["ref_no"]), (&json!(7), &json!(3)));
        // A ground text is not searched for a flight.
        assert_eq!((&v["flight"], &v["ads_c"]), (&Value::Null, &Value::Null));
    }

    /// An aircraft's ADS-C report: the figures DecAero's test has.
    #[test]
    fn an_ads_c_report() {
        let text = "F58ANZ0124/AKLCDYA.ADS.N705DN07EEE19454DAC7D010D21D0DEEEC44556208024029F0588C71D7884D000E13B90F00000F12C1A280001029305F1019F4";
        let v = event_record(&acars(text, "B6", true), RT, None, None, "", None).unwrap();
        assert_eq!(v["direction"], "from_aircraft");
        assert_eq!(v["flight"], "NZ124");
        let groups = v["ads_c"]["groups"].as_array().unwrap();
        let names: Vec<_> = groups
            .iter()
            .map(|g| g["group"].as_str().unwrap())
            .collect();
        assert_eq!(names[0], "position");
        assert!(names.contains(&"earth_reference"), "{names:?}");
        let lat = groups[0]["latitude_deg"].as_f64().unwrap();
        let want = adsc::parse(text);
        let Some(adsc::Group::Position { latitude, .. }) = want.position() else {
            panic!("no position")
        };
        assert!((lat - latitude).abs() < 1e-5);
    }

    #[test]
    fn bursts_and_notes() {
        let log = |title: &str, text: &str| {
            let ev = Event::Log {
                channel: 1,
                kind: Kind::Rt(1200),
                seconds: 3.0,
                aes: None,
                ges: None,
                title: title.into(),
                text: text.into(),
            };
            event_record(&ev, RT, None, None, "", None).unwrap()
        };
        let q = "Es/N0 9.3 dB, pre-FEC BER 1.2e-3";
        let v = log(
            "R burst: user data 1 of 2",
            &format!("2B 7B 89 63 E6 90 01 02 03 04 05 06 07 08 09 0A 0B\n{q}"),
        );
        assert_eq!(v["record"], "burst");
        assert_eq!((&v["burst"], &v["es_n0_db"]), (&json!("R"), &json!(9.3)));
        assert_eq!(v["pre_fec_ber"], 1.2e-3);
        assert_eq!(
            v["fields"],
            json!({ "q_no": 7, "ref_no": 3, "part": 1, "parts": 2, "octets": 11 })
        );
        let v = log(
            "R burst: acknowledge",
            &format!("00 00 62 63 E6 90 01 02 03 04 05 06 07 08 09 0A 0B\n{q}"),
        );
        assert_eq!(
            (&v["type"], &v["name"]),
            (&json!(0x62), &json!("acknowledge"))
        );
        let v = log("T burst: 3 of 4 units good", q);
        assert_eq!((&v["units_good"], &v["units"]), (&json!(3), &json!(4)));
        assert_eq!(v["es_n0_db"], 9.3);
        let v = log("carrier found again", "sync was lost");
        assert_eq!(
            (&v["record"], &v["detail"]),
            (&json!("note"), &json!("sync was lost"))
        );
    }

    /// Not twice: the assignment's own signal unit is the record.
    #[test]
    fn an_assignment_is_recorded_once() {
        let b = [
            0x34, 0x7C, 0x4A, 0x21, 0x82, 0, 0x33, 0x55, 0x33, 0x55, 0, 0,
        ];
        let Meaning::Assignment(assignment) = su::p_meaning(&b) else {
            panic!("not an assignment")
        };
        let ev = Event::Assignment {
            channel: 1,
            seconds: 0.0,
            assignment,
        };
        assert!(event_record(&ev, P600, None, None, "", None).is_none());
    }
}
