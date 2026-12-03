// made by CasualArclamp
//! The client against a stand-in SDR++ server on the loopback: the packets
//! `core/src/server.cpp` sends and the commands it takes, with a menu of a
//! rate combo and a gain slider.

use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::menu::build::{List, read_value};
use super::*;

const RATES: [f64; 2] = [1e6, 2.4e6];
/// Samples in each baseband packet.
const BLOCK: usize = 500;

/// What the stand-in server was told, for the tests to look at.
#[derive(Default, Debug)]
struct Seen {
    running: bool,
    starts: u32,
    stops: u32,
    frequency: f64,
    sample_type: u8,
    compression: bool,
    rate_index: usize,
    gain: f32,
    /// Sample counter: the ramp carries on from packet to packet.
    n: usize,
}

/// The value of sample `n`: a ramp, small enough that the per-buffer scale
/// matters (the peak is 0.25, not 1).
fn ramp(n: usize) -> (f32, f32) {
    let v = (n % 200) as f32 / 800.0;
    (v, -v / 2.0)
}

fn packet(kind: u32, body: &[u8]) -> Vec<u8> {
    let mut p = kind.to_le_bytes().to_vec();
    p.extend_from_slice(&((8 + body.len()) as u32).to_le_bytes());
    p.extend_from_slice(body);
    p
}

fn command(kind: u32, cmd: u32, data: &[u8]) -> Vec<u8> {
    let mut body = cmd.to_le_bytes().to_vec();
    body.extend_from_slice(data);
    packet(kind, &body)
}

/// The server's menu as it is now (`server::drawMenu` with a made-up radio).
fn menu_bytes(seen: &Seen) -> Vec<u8> {
    let mut l = List::default();
    if seen.running {
        l.step(0x02); // begin disabled
    }
    l.step(0x00); // fill width
    l.step(0x80)
        .string("##rate")
        .int(seen.rate_index as i32)
        .string("1 MS/s\x002.4 MS/s\0")
        .int(-1);
    if seen.running {
        l.step(0x03); // end disabled
    }
    l.step(0x87).string("Gain");
    l.step(0x89)
        .string("##gain")
        .float(seen.gain)
        .float(0.0)
        .float(50.0)
        .float(0.5)
        .int(9);
    l.0
}

/// One baseband body as `SampleStreamCompressor::process` writes it.
fn baseband(seen: &mut Seen) -> Vec<u8> {
    let samples: Vec<(f32, f32)> = (0..BLOCK).map(|i| ramp(seen.n + i)).collect();
    seen.n += BLOCK;
    let peak = samples.iter().fold(0f32, |m, s| m.max(s.0).max(s.1));
    let mut b = vec![0, 0, seen.sample_type, 0];
    match seen.sample_type {
        0 => {
            b.extend_from_slice(&peak.to_le_bytes());
            for (i, q) in samples {
                for v in [i, q] {
                    b.push(((v * 128.0 / peak).round().clamp(-128.0, 127.0) as i8) as u8);
                }
            }
        }
        1 => {
            b.extend_from_slice(&peak.to_le_bytes());
            for (i, q) in samples {
                for v in [i, q] {
                    let s = (v * 32768.0 / peak).round().clamp(-32768.0, 32767.0) as i16;
                    b.extend_from_slice(&s.to_le_bytes());
                }
            }
        }
        _ => {
            b.extend_from_slice(&0f32.to_le_bytes());
            for (i, q) in samples {
                b.extend_from_slice(&i.to_le_bytes());
                b.extend_from_slice(&q.to_le_bytes());
            }
        }
    }
    b
}

/// Serve one client until it goes away.
fn serve(mut s: TcpStream, seen: &Mutex<Seen>) -> std::io::Result<()> {
    s.set_read_timeout(Some(Duration::from_millis(2)))?;
    s.write_all(&command(
        PACKET_COMMAND,
        CMD_SET_SAMPLERATE,
        &RATES[0].to_le_bytes(),
    ))?;
    let mut inbox: Vec<u8> = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match s.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => inbox.extend_from_slice(&buf[..n]),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(e) => return Err(e),
        }
        // Every whole packet in the inbox.
        while inbox.len() >= 8 {
            let size = u32::from_le_bytes(inbox[4..8].try_into().unwrap()) as usize;
            if inbox.len() < size {
                break;
            }
            let p: Vec<u8> = inbox.drain(..size).collect();
            let cmd = u32::from_le_bytes(p[8..12].try_into().unwrap());
            let data = &p[12..];
            let mut st = seen.lock().unwrap();
            match cmd {
                CMD_GET_UI => {
                    s.write_all(&command(PACKET_COMMAND_ACK, CMD_GET_UI, &menu_bytes(&st)))?;
                }
                CMD_UI_ACTION => {
                    let (id, rest) = read_value(&data[1..]).expect("an action's label");
                    let (value, _) = read_value(rest).expect("an action's value");
                    match (id, value) {
                        (Value::Text(id), Value::Int(i)) if id == "##rate" => {
                            st.rate_index = i as usize;
                            // As SDR++: the new rate goes out before the answer.
                            s.write_all(&command(
                                PACKET_COMMAND,
                                CMD_SET_SAMPLERATE,
                                &RATES[st.rate_index].to_le_bytes(),
                            ))?;
                        }
                        // A radio rounds a gain to what it has.
                        (Value::Text(id), Value::Float(g)) if id == "##gain" => {
                            st.gain = (g * 2.0).round() / 2.0;
                        }
                        other => panic!("unexpected action {other:?}"),
                    }
                    if data[0] != 0 {
                        s.write_all(&command(
                            PACKET_COMMAND_ACK,
                            CMD_UI_ACTION,
                            &menu_bytes(&st),
                        ))?;
                    }
                }
                CMD_START => {
                    st.running = true;
                    st.starts += 1;
                }
                CMD_STOP => {
                    st.running = false;
                    st.stops += 1;
                }
                CMD_SET_FREQUENCY => {
                    st.frequency = f64::from_le_bytes(data.try_into().unwrap());
                    s.write_all(&command(PACKET_COMMAND_ACK, CMD_SET_FREQUENCY, &[]))?;
                }
                CMD_SET_SAMPLE_TYPE => st.sample_type = data[0],
                CMD_SET_COMPRESSION => st.compression = data[0] != 0,
                // `server::sendError(ERROR_INVALID_COMMAND)`.
                _ => s.write_all(&packet(PACKET_ERROR, &[2]))?,
            }
        }
        let mut st = seen.lock().unwrap();
        if st.running {
            let body = baseband(&mut st);
            if st.compression {
                let z = ruzstd::encoding::compress_to_vec(
                    body.as_slice(),
                    ruzstd::encoding::CompressionLevel::Fastest,
                );
                s.write_all(&packet(PACKET_BASEBAND_COMPRESSED, &z))?;
            } else {
                s.write_all(&packet(PACKET_BASEBAND, &body))?;
            }
        }
    }
}

/// Start the stand-in server. Like SDR++, it serves one client and tells
/// any other to go away.
fn server() -> (String, Arc<Mutex<Seen>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let for_thread = Arc::clone(&seen);
    std::thread::spawn(move || {
        let busy = Arc::new(Mutex::new(false));
        for s in listener.incoming() {
            let Ok(mut s) = s else { return };
            if *busy.lock().unwrap() {
                let _ = s.write_all(&command(PACKET_COMMAND, CMD_DISCONNECT, &[]));
                // As SDR++: a moment for the client to read it.
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            *busy.lock().unwrap() = true;
            let (seen, busy) = (Arc::clone(&for_thread), Arc::clone(&busy));
            std::thread::spawn(move || {
                let _ = serve(s, &seen);
                *busy.lock().unwrap() = false;
            });
        }
    });
    (addr, seen)
}

/// Read until `want` samples that are not the idle silence have come.
fn read_samples(src: &mut SdrppSource, want: usize) -> Vec<Iq> {
    let mut all = Vec::new();
    let mut block = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while all.len() < want {
        assert!(Instant::now() < deadline, "no samples from the server");
        let n = src.read(&mut block).unwrap();
        if n != IDLE_SAMPLES {
            all.extend_from_slice(&block);
        }
    }
    all
}

/// Wait up to 5 s for `ok` to hold of what the server saw.
fn wait_for(seen: &Mutex<Seen>, ok: impl Fn(&Seen) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ok(&seen.lock().unwrap()) {
        assert!(
            Instant::now() < deadline,
            "the server never saw it: {:?}",
            seen.lock().unwrap()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The samples must be a stretch of the ramp, to within `tolerance`.
fn assert_ramp(got: &[Iq], tolerance: f32) {
    let start = (0..200)
        .find(|&n| (ramp(n).0 - got[0].re).abs() <= tolerance && {
            // the ramp is ambiguous within the tolerance: check the next too
            (ramp(n + 1).0 - got[1].re).abs() <= tolerance
        })
        .expect("the first samples are on the ramp");
    for (k, s) in got.iter().enumerate() {
        let (i, q) = ramp(start + k);
        assert!(
            (s.re - i).abs() <= tolerance && (s.im - q).abs() <= tolerance,
            "sample {k}: {s:?}, expected ({i}, {q})"
        );
    }
}

#[test]
fn the_address_gets_the_default_port() {
    assert_eq!(with_port("pi.local").unwrap(), "pi.local:5259");
    assert_eq!(with_port("10.0.0.2:6000").unwrap(), "10.0.0.2:6000");
    assert_eq!(with_port("sdrpp://10.0.0.2/").unwrap(), "10.0.0.2:5259");
    assert_eq!(with_port("::1").unwrap(), "[::1]:5259");
    assert_eq!(with_port("[::1]:6000").unwrap(), "[::1]:6000");
    assert!(with_port(" ").is_err());
}

#[test]
fn connect_reads_the_rate_and_the_menu() {
    let (addr, seen) = server();
    let c = SdrppControl::connect(&addr).unwrap();
    assert_eq!(c.sample_rate(), 1e6);
    let (generation, menu) = c.menu();
    assert_eq!(generation, 1);
    assert!(
        matches!(&menu[1], Widget::Combo { id, value: 0, items } if id == "##rate" && items.len() == 2),
        "{menu:?}"
    );
    assert!(!c.streaming());
    // The stop that unlocks a menu left locked by a client that vanished.
    assert_eq!(seen.lock().unwrap().stops, 1);
}

#[test]
fn every_sample_type_decodes_to_the_same_signal() {
    for (sample, compression, tolerance) in [
        (SdrppSample::Float32, false, 0.0),
        (SdrppSample::Int16, false, 2e-5),
        (SdrppSample::Int8, false, 2.5e-3),
        (SdrppSample::Int16, true, 2e-5),
        (SdrppSample::Float32, true, 0.0),
    ] {
        let (addr, seen) = server();
        let mut src = SdrppSource::open(&SdrppSettings {
            addr,
            sample,
            compression,
            center_hz: 1_090e6,
        })
        .unwrap();
        assert_eq!(src.sample_rate(), 1e6);
        assert_eq!(src.center_freq(), 1_090e6);
        let got = read_samples(&mut src, 3 * BLOCK);
        assert_ramp(&got, tolerance);
        let st = seen.lock().unwrap();
        assert_eq!(st.frequency, 1_090e6);
        assert_eq!(st.sample_type, sample.wire());
        assert_eq!(st.compression, compression);
        assert_eq!(st.starts, 1);
    }
}

#[test]
fn an_action_changes_the_menu_and_the_rate() {
    let (addr, seen) = server();
    let c = SdrppControl::connect(&addr).unwrap();
    c.action_wait("##rate", &Value::Int(1)).unwrap();
    assert_eq!(c.sample_rate(), 2.4e6);
    c.action_wait("##gain", &Value::Float(12.3)).unwrap();
    let (_, menu) = c.menu();
    assert!(
        menu.iter().any(|w| matches!(w, Widget::SliderFloat { id, value, .. }
            if id == "##gain" && *value == 12.5)),
        "the menu shows the gain the server rounded to: {menu:?}"
    );
    assert_eq!(seen.lock().unwrap().rate_index, 1);
    // A source started now runs at the new rate.
    let src = SdrppSource::start(&c, &SdrppSettings::default()).unwrap();
    assert_eq!(src.sample_rate(), 2.4e6);
}

#[test]
fn stopping_keeps_the_connection_for_the_next_start() {
    let (addr, seen) = server();
    let c = SdrppControl::connect(&addr).unwrap();
    let settings = SdrppSettings::default();
    let mut src = SdrppSource::start(&c, &settings).unwrap();
    assert!(c.streaming());
    assert!(
        SdrppSource::start(&c, &settings).is_err(),
        "one source at a time"
    );
    read_samples(&mut src, BLOCK);
    // The menu asked for after Start has the rate greyed out.
    wait_for(&seen, |s| s.running);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !matches!(c.menu().1.first(), Some(Widget::BeginDisabled)) {
        assert!(Instant::now() < deadline, "the menu never showed the start");
        std::thread::sleep(Duration::from_millis(5));
    }
    drop(src);
    wait_for(&seen, |s| !s.running && s.stops == 2);
    assert!(c.is_open() && !c.streaming());
    let mut src = SdrppSource::start(&c, &settings).unwrap();
    let got = read_samples(&mut src, 2 * BLOCK);
    assert_ramp(&got, 2e-5);
    assert_eq!(seen.lock().unwrap().starts, 2);
}

#[test]
fn a_tune_reaches_the_server() {
    let (addr, seen) = server();
    let mut src = SdrppSource::open(&SdrppSettings {
        addr,
        ..SdrppSettings::default()
    })
    .unwrap();
    assert_eq!(seen.lock().unwrap().frequency, 0.0, "0 leaves the tuning");
    read_samples(&mut src, BLOCK);
    src.control().tune(1_545.5e6).unwrap();
    assert_eq!(src.center_freq(), 1_545.5e6);
    wait_for(&seen, |s| s.frequency == 1_545.5e6);
    // Samples still come after the buffers the retune threw away.
    read_samples(&mut src, BLOCK);
}

#[test]
fn a_busy_server_is_reported() {
    let (addr, _seen) = server();
    let _first = SdrppControl::connect(&addr).unwrap();
    let e = SdrppControl::connect(&addr).err().expect("a second client");
    assert!(e.to_string().contains("busy"), "{e}");
}

#[test]
fn a_server_that_goes_away_ends_the_stream_with_an_error() {
    // A server that takes the connection, answers the menu and hangs up.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let rate = command(PACKET_COMMAND, CMD_SET_SAMPLERATE, &2e6f64.to_le_bytes());
        let ui = command(PACKET_COMMAND_ACK, CMD_GET_UI, &[]);
        s.write_all(&rate).unwrap();
        s.write_all(&ui).unwrap();
        std::thread::sleep(Duration::from_millis(300));
    });
    let mut src = SdrppSource::open(&SdrppSettings {
        addr,
        ..SdrppSettings::default()
    })
    .unwrap();
    let mut block = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    let e = loop {
        assert!(Instant::now() < deadline, "the stream never ended");
        if let Err(e) = src.read(&mut block) {
            break e;
        }
    };
    assert!(e.to_string().contains("closed the connection"), "{e}");
    assert!(!src.control().is_open());
}

#[test]
fn something_that_is_not_an_sdrpp_server_is_refused() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        // An rtl_tcp header and samples: a "packet" far too large.
        let _ = s.write_all(b"RTL0\0\0\0\x05\xff\xff\xff\xff");
        let _ = s.write_all(&[0x80; 4096]);
        std::thread::sleep(Duration::from_millis(500));
    });
    let e = SdrppControl::connect(&addr).err().expect("not a server");
    assert!(e.to_string().contains("not an SDR++ server"), "{e}");
}
