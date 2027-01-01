// made by CasualArclamp
//! `decsat decode`: run one decoder over a capture and report what it finds
//! — the same VFO the GUI runs, fed from the file, with a status line every
//! couple of seconds and a full report at the end (structure found, payload,
//! E1 timeslots, text, frame structure).
//!
//! With `--hackrf <MHz>` the source is the HackRF instead (receive only, its
//! antenna power forced off), with `--fobos <MHz>` a Fobos SDR, with `--airspy <MHz>` an Airspy, with `--sdrplay <MHz>` an SDRplay RSP (RSPduo), with `--pluto <MHz>` an ADALM-PLUTO / Pluto+: a status line every 30 s, a report at the end
//! (`--seconds`) — for watching a carrier unattended, e.g. a FastLink link
//! with `--record-on-activity` until a voice channel speaks. With `--net
//! URL` it is raw IQ from another program (SDR++'s IQ Exporter, GNU Radio,
//! rtl_tcp), live in the same way.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use decsat_core::{Modulation, SampleFormat};
use decsat_engine::{DecoderKind, Engine, EngineOptions, SourceState, VfoSettings, VfoStatus};
use decsat_io::{IqFileReader, IqSource};

pub struct DecodeArgs {
    pub file: Option<PathBuf>,
    /// Live: the HackRF's centre frequency, MHz, and its gains.
    pub hackrf: Option<f64>,
    /// Live: raw IQ over the network, and its sample type.
    pub net: Option<String>,
    /// Live: raw IQ from a decsat-server.
    pub remote: crate::remote::RemoteIqArgs,
    /// Live: an SDR++ server.
    pub sdrpp: crate::sdrpp::SdrppArgs,
    pub iq: String,
    pub lna: u16,
    pub vga: u16,
    pub amp: bool,
    /// Live: the Fobos SDR's centre frequency, MHz, its LNA step and VGA dB.
    pub fobos: Option<f64>,
    #[cfg_attr(not(feature = "fobos"), allow(dead_code))]
    pub fobos_lna: u8,
    #[cfg_attr(not(feature = "fobos"), allow(dead_code))]
    pub fobos_vga: u16,
    /// Live: the Airspy's centre frequency, MHz, and its gain step/table.
    pub airspy: Option<f64>,
    #[cfg_attr(not(feature = "airspy"), allow(dead_code))]
    pub airspy_gain: u8,
    #[cfg_attr(not(feature = "airspy"), allow(dead_code))]
    pub airspy_sensitivity: bool,
    /// Live: the SDRplay RSP's centre frequency, MHz, LNA state, IF gain
    /// reduction dB and tuner.
    pub sdrplay: Option<f64>,
    #[cfg_attr(not(feature = "sdrplay"), allow(dead_code))]
    pub sdrplay_lna: u8,
    #[cfg_attr(not(feature = "sdrplay"), allow(dead_code))]
    pub sdrplay_gr: u8,
    #[cfg_attr(not(feature = "sdrplay"), allow(dead_code))]
    pub sdrplay_tuner_b: bool,
    /// Antenna-port power (bias tee) on the HackRF, Airspy or SDRplay.
    pub bias_tee: bool,
    /// Live: the Pluto's centre frequency, MHz, how to reach it, its gain
    /// (dB or `agc`) and whether to refuse 8-bit IQ.
    pub pluto: Option<f64>,
    #[cfg_attr(not(feature = "pluto"), allow(dead_code))]
    pub pluto_uri: String,
    #[cfg_attr(not(feature = "pluto"), allow(dead_code))]
    pub pluto_gain: String,
    #[cfg_attr(not(feature = "pluto"), allow(dead_code))]
    pub pluto_16bit: bool,
    /// Divide a live source's rate by this (1 = as it comes).
    pub decimate: u32,
    /// Stop after this long.
    pub seconds: Option<f64>,
    /// fastlink: record while a TDM channel is active.
    pub record_on_activity: bool,
    pub format: Option<SampleFormat>,
    pub rate: Option<f64>,
    pub decoder: String,
    pub offset: f64,
    pub bandwidth: Option<f64>,
    pub symbol_rate: Option<f64>,
    pub modulation: Option<String>,
    /// Coded modems: the data's descrambler (see
    /// [`decsat_modem::scrambler::Spec`]); `None` to search.
    pub descrambler: Option<String>,
    /// tpc: the modem's UW ([`decsat_modem::tpc2964::parse_uw`]); `None`
    /// for the codes' own, and the blind search.
    pub uw: Option<String>,
    pub out: Option<PathBuf>,
    pub fast: bool,
    pub e1_record: Option<u8>,
    /// fastlink: record the TDM multiplex's call voice.
    pub tdm_record: bool,
    /// Record a link's programme audio (apt-X in IBS).
    pub programme_record: bool,
    /// psk: how the .bin numbers the symbols.
    pub labels: String,
    pub subcarrier: Option<f64>,
    /// cid: low-SNR mode.
    pub low_snr: bool,
    /// cid: the clock correction, ppm.
    pub clock_ppm: f64,
    /// psk: bits rather than symbol bytes.
    pub bits: bool,
    /// DVB-S2: append the good BBFRAMEs here.
    pub bbframes: Option<PathBuf>,
    /// Feed the IP live to a Wireshark started for it.
    pub wireshark: bool,
    /// pool: an outbound VFO (offset:bandwidth, Hz, and `:ip` for a hub
    /// that signals in GSE) whose burst plan times the pool's bursts.
    pub plan_from: Option<String>,
}

pub(crate) fn decoder_by_name(name: &str) -> Result<DecoderKind> {
    Ok(match name {
        "id" | "identify" => DecoderKind::Identify,
        "ip" | "gse" => DecoderKind::Dvbs2Ip,
        "ns4" => DecoderKind::Ns4,
        "ts" => DecoderKind::Dvbs2Ts,
        "dvbs" => DecoderKind::DvbsTs,
        "tpc" | "tpc2964" => DecoderKind::Tpc2964,
        "cdm600" | "cdm600-voice" | "cdm" => DecoderKind::Cdm600Voice,
        "fastlink" | "fl" => DecoderKind::FastLink,
        "viterbi" | "vit" => DecoderKind::Viterbi,
        "cdm570" | "570" => DecoderKind::Cdm570,
        "trunk" | "cdm570-trunk" => DecoderKind::Cdm570Trunk,
        "auto" | "cdm-auto" => DecoderKind::CdmAuto,
        "cid" | "carrier-id" => DecoderKind::CarrierId,
        "psk" => DecoderKind::PskSymbols,
        "tdma" => DecoderKind::Tdma,
        "pool" | "return-pool" => DecoderKind::ReturnPool,
        "is19" | "is19-outbound" | "i19" => DecoderKind::Is19Outbound,
        "bgan" | "inmarsat" => DecoderKind::Bgan,
        "aero" => DecoderKind::Aero,
        "gmr2" | "gmr2+" | "isatphone" => DecoderKind::Gmr2,
        "stdc" | "std-c" | "inmarsat-c" => DecoderKind::Stdc,
        "beacon" | "tlm" | "telemetry" => DecoderKind::Beacon,
        "p3" | "p3-beacon" | "qo100" | "ao40" => DecoderKind::P3Beacon,
        "hs" | "hs-beacon" | "hsmodem" | "multimedia" => DecoderKind::HsBeacon,
        "barker" | "b11" | "barker-tdm" => DecoderKind::BarkerTdm,
        other => bail!(
            "unknown decoder `{other}` (id, ip, ts, dvbs, tpc, cdm600, cdm570, trunk, auto, fastlink, viterbi, cid, psk, tdma, is19, bgan, aero, gmr2, stdc, beacon, p3, hs, barker)"
        ),
    })
}

fn modulation_by_name(name: &str) -> Result<Modulation> {
    Ok(match name.to_ascii_lowercase().as_str() {
        "bpsk" => Modulation::Bpsk,
        "qpsk" => Modulation::Qpsk,
        "8psk" => Modulation::Psk8,
        "16apsk" => Modulation::Apsk16,
        "32apsk" => Modulation::Apsk32,
        "8qam" => Modulation::Qam8,
        "16qam" => Modulation::Qam16,
        "64qam" => Modulation::Qam64,
        other => bail!("unknown modulation `{other}`"),
    })
}

/// The HackRF at `mhz`, `rate` samples a second.
#[cfg(feature = "hackrf")]
fn hackrf_source(a: &DecodeArgs, mhz: f64, rate: f64) -> Result<Box<dyn IqSource>> {
    use decsat_io::{HackRfGains, HackRfSettings, HackRfSource};
    let src = HackRfSource::open(HackRfSettings {
        center_hz: (mhz * 1e6).round() as u64,
        sample_rate: rate.round() as u32,
        gains: HackRfGains {
            amp: a.amp,
            lna_db: a.lna,
            vga_db: a.vga,
        }
        .snapped(),
        bias_tee: a.bias_tee,
    })?;
    Ok(Box::new(src))
}

#[cfg(not(feature = "hackrf"))]
fn hackrf_source(_: &DecodeArgs, _: f64, _: f64) -> Result<Box<dyn IqSource>> {
    bail!("this build has no HackRF support (the `hackrf` feature)")
}

/// The Fobos SDR at `mhz`, at the board's rate nearest `rate`. Returns the
/// rate it runs at.
#[cfg(feature = "fobos")]
fn fobos_source(a: &DecodeArgs, mhz: f64, rate: f64) -> Result<(Box<dyn IqSource>, f64)> {
    use decsat_io::{FobosGains, FobosSettings, FobosSource};
    let src = FobosSource::open(FobosSettings {
        center_hz: (mhz * 1e6).round() as u64,
        sample_rate: rate.round() as u32,
        gains: FobosGains {
            lna: a.fobos_lna,
            vga: (a.fobos_vga / 2).min(31) as u8,
        }
        .snapped(),
        external_clock: false,
    })?;
    let rate = src.sample_rate();
    println!("{}", src.describe());
    Ok((Box::new(src), rate))
}

/// The Airspy at `mhz`, at the board's rate nearest `rate`.
#[cfg(feature = "airspy")]
fn airspy_source(a: &DecodeArgs, mhz: f64, rate: f64) -> Result<(Box<dyn IqSource>, f64)> {
    use decsat_io::{AirspyGainMode, AirspyGains, AirspySettings, AirspySource};
    let src = AirspySource::open(AirspySettings {
        center_hz: (mhz * 1e6).round() as u64,
        sample_rate: rate.round() as u32,
        gains: AirspyGains {
            mode: if a.airspy_sensitivity {
                AirspyGainMode::Sensitivity
            } else {
                AirspyGainMode::Linearity
            },
            step: a.airspy_gain,
        }
        .snapped(),
        bias_tee: a.bias_tee,
    })?;
    let rate = src.sample_rate();
    println!("{}", src.describe());
    Ok((Box::new(src), rate))
}

#[cfg(not(feature = "airspy"))]
fn airspy_source(_: &DecodeArgs, _: f64, _: f64) -> Result<(Box<dyn IqSource>, f64)> {
    bail!("this build has no Airspy support (the `airspy` feature)")
}

/// The SDRplay RSP at `mhz`, `rate` samples a second (2–10.667 MS/s).
#[cfg(feature = "sdrplay")]
fn sdrplay_source(a: &DecodeArgs, mhz: f64, rate: f64) -> Result<(Box<dyn IqSource>, f64)> {
    use decsat_io::{SdrplayGains, SdrplaySettings, SdrplaySource};
    let src = SdrplaySource::open(SdrplaySettings {
        center_hz: (mhz * 1e6).round() as u64,
        sample_rate: rate.round() as u32,
        gains: SdrplayGains {
            lna: a.sdrplay_lna,
            gr: a.sdrplay_gr,
        }
        .snapped(),
        tuner_b: a.sdrplay_tuner_b,
        bias_tee: a.bias_tee,
    })?;
    let rate = src.sample_rate();
    println!("{}", src.describe());
    Ok((Box::new(src), rate))
}

#[cfg(not(feature = "sdrplay"))]
fn sdrplay_source(_: &DecodeArgs, _: f64, _: f64) -> Result<(Box<dyn IqSource>, f64)> {
    bail!("this build has no SDRplay support (the `sdrplay` feature)")
}

/// The ADALM-PLUTO / Pluto+ at `mhz`, `rate` samples a second.
#[cfg(feature = "pluto")]
fn pluto_source(a: &DecodeArgs, mhz: f64, rate: f64) -> Result<(Box<dyn IqSource>, f64)> {
    use decsat_io::{EightBit, PlutoGain, PlutoSettings, PlutoSource, PlutoUri};
    let uri: PlutoUri = a
        .pluto_uri
        .parse()
        .map_err(|e: String| anyhow::anyhow!("--pluto-uri: {e}"))?;
    let gain = if a.pluto_gain.eq_ignore_ascii_case("agc") {
        PlutoGain::Agc
    } else {
        PlutoGain::Manual(
            a.pluto_gain
                .parse()
                .with_context(|| format!("--pluto-gain {}: dB or agc", a.pluto_gain))?,
        )
    };
    let src = PlutoSource::open(PlutoSettings {
        uri,
        center_hz: mhz * 1e6,
        sample_rate: rate,
        bandwidth: None,
        gain,
        eight_bit: if a.pluto_16bit {
            EightBit::Off
        } else {
            EightBit::Auto
        },
    })?;
    let rate = src.sample_rate();
    println!("{}", src.describe());
    Ok((Box::new(src), rate))
}

#[cfg(not(feature = "pluto"))]
fn pluto_source(_: &DecodeArgs, _: f64, _: f64) -> Result<(Box<dyn IqSource>, f64)> {
    bail!("this build has no ADALM-PLUTO support (the `pluto` feature)")
}

#[cfg(not(feature = "fobos"))]
fn fobos_source(_: &DecodeArgs, _: f64, _: f64) -> Result<(Box<dyn IqSource>, f64)> {
    bail!("this build has no Fobos SDR support (the `fobos` feature)")
}

pub fn decode(a: DecodeArgs) -> Result<()> {
    let kind = decoder_by_name(&a.decoder)?;
    let live = a.hackrf.is_some()
        || a.fobos.is_some()
        || a.airspy.is_some()
        || a.sdrplay.is_some()
        || a.pluto.is_some()
        || a.net.is_some()
        || a.sdrpp.sdrpp.is_some()
        || a.remote.remote.is_some();
    let (source, rate): (Box<dyn IqSource>, f64) = if let Some(addr) = &a.remote.remote {
        let want = a.rate.context("give --rate: the radio's sample rate")?;
        let src = crate::remote::open_iq(&a.remote, addr, want)?;
        let rate = src.sample_rate();
        println!("live from {} (receive only)", src.describe());
        (Box::new(src), rate)
    } else if let Some(addr) = &a.sdrpp.sdrpp {
        let src = crate::sdrpp::open(&a.sdrpp, addr)?;
        let rate = src.sample_rate();
        (Box::new(src), rate)
    } else if a.net.is_some() {
        use decsat_io::{NetIqSettings, NetIqSource, NetSample};
        let url = a.net.as_deref().unwrap_or_default();
        let (mode, addr) = NetIqSettings::parse_url(url)?;
        let sample = NetSample::parse(&a.iq)
            .with_context(|| format!("--iq {}: int8, uint8, int16, int32 or float32", a.iq))?;
        let rate = a
            .rate
            .context("give --rate: a network stream does not say its rate")?;
        let src = NetIqSource::open(NetIqSettings {
            mode,
            addr,
            sample,
            sample_rate: rate,
            center_hz: 0.0,
        })?;
        println!("live from {}", src.describe());
        (Box::new(src), rate)
    } else if let Some(mhz) = a.pluto {
        let (src, rate) = pluto_source(&a, mhz, a.rate.unwrap_or(4e6))?;
        println!(
            "live from the Pluto at {mhz:.4} MHz, {:.3} MS/s (receive only)",
            rate / 1e6
        );
        (src, rate)
    } else if let Some(mhz) = a.airspy {
        let (src, rate) = airspy_source(&a, mhz, a.rate.unwrap_or(6e6))?;
        println!(
            "live from the Airspy at {mhz:.4} MHz, {:.3} MS/s (receive only)",
            rate / 1e6
        );
        (src, rate)
    } else if let Some(mhz) = a.sdrplay {
        let (src, rate) = sdrplay_source(&a, mhz, a.rate.unwrap_or(8e6))?;
        println!(
            "live from the SDRplay at {mhz:.4} MHz, {:.3} MS/s (receive only)",
            rate / 1e6
        );
        (src, rate)
    } else if let Some(mhz) = a.fobos {
        let (src, rate) = fobos_source(&a, mhz, a.rate.unwrap_or(8e6))?;
        println!(
            "live from the Fobos SDR at {mhz:.4} MHz, {:.3} MS/s (receive only)",
            rate / 1e6
        );
        (src, rate)
    } else {
        match (a.hackrf, &a.file) {
            (Some(mhz), _) => {
                let rate = a.rate.unwrap_or(2e6);
                let src = hackrf_source(&a, mhz, rate)?;
                println!(
                    "live from the HackRF at {mhz:.4} MHz, {:.3} MS/s, LNA {} dB, VGA {} dB{} \
                 (receive only)",
                    rate / 1e6,
                    a.lna,
                    a.vga,
                    if a.amp { ", amp on" } else { "" }
                );
                (src, rate)
            }
            (None, Some(file)) => {
                let (fmt, rate) = crate::capture_format_rate(file, a.format, a.rate)?;
                let reader = IqFileReader::open(file, fmt, rate, 1 << 16)
                    .with_context(|| format!("opening {}", file.display()))?;
                println!("decoding {} at {:.3} MS/s", reader.describe(), rate / 1e6);
                (Box::new(reader), rate)
            }
            (None, None) => bail!(
                "give a capture, --hackrf / --fobos / --airspy / --sdrplay / --pluto <MHz>, --net tcp://HOST:PORT or --sdrpp HOST"
            ),
        }
    };
    // Decimation, for any live source: everything after sees the lower rate.
    let (source, rate) = if a.decimate > 1 && source.is_live() {
        let src = decsat_io::Decimate::wrap(source, a.decimate);
        let rate = src.sample_rate();
        println!("decimated {}× to {:.4} MS/s", a.decimate, rate / 1e6);
        (src, rate)
    } else {
        (source, rate)
    };

    // Real time by default: a VFO that falls behind drops blocks, and a
    // decoder fed with holes reports them as faults of the signal.
    let mut eng = Engine::start(
        source,
        EngineOptions {
            realtime: !a.fast || live,
            loop_file: false,
            ..Default::default()
        },
    );
    let mut s = VfoSettings::new("decode", a.offset, a.bandwidth.unwrap_or(0.9 * rate), kind);
    s.symbol_rate = a.symbol_rate;
    if let Some(m) = &a.modulation {
        s.psk_modulation = Some(modulation_by_name(m)?);
    }
    if let Some(d) = &a.descrambler {
        // Checked here, so a typing error stops the run instead of quietly
        // searching.
        decsat_modem::scrambler::Spec::parse(d)
            .map_err(|e| anyhow::anyhow!("--descrambler: {e}"))?;
        s.descrambler = d.clone();
    }
    if let Some(u) = &a.uw {
        decsat_modem::tpc2964::parse_uw(u).map_err(|e| anyhow::anyhow!("--uw: {e}"))?;
        s.tpc_uw = u.clone();
    }
    {
        use decsat_engine::psk::SymbolLabels;
        s.symbol_labels = match a.labels.to_ascii_lowercase().as_str() {
            "standard" | "std" => SymbolLabels::Standard,
            "natural" | "position" => SymbolLabels::Natural,
            "gray" | "grey" => SymbolLabels::Gray,
            other => bail!("--labels: `{other}` (want standard, natural or gray)"),
        };
    }
    s.beacon_tune.subcarrier_hz = a.subcarrier;
    s.cid_low_snr = a.low_snr;
    s.clock_ppm = a.clock_ppm;
    s.psk_bits = a.bits;
    s.bbframes = a.bbframes.clone();
    s.wireshark = a.wireshark.then_some(1);
    if let Some(dir) = &a.out {
        // Record throughout, or (--record-on-activity) only while a channel
        // of a FastLink's multiplex is active.
        s.record = !a.record_on_activity;
        s.pcap = s.record;
        s.record_on_activity = a.record_on_activity;
        s.record_dir = dir.clone();
    } else if a.record_on_activity {
        bail!("--record-on-activity needs --out");
    }
    if a.e1_record.is_some() && a.out.is_none() {
        bail!("--e1-record needs --out");
    }
    s.e1_record = a.e1_record;
    // Offline the voice is recorded (--e1-record), not played: the file
    // may run faster than real time. An Aero call has no recording: it is
    // played, unless the file runs fast.
    s.voice_auto = kind == DecoderKind::Aero && (!a.fast || live);
    if a.tdm_record && a.out.is_none() {
        bail!("--tdm-record needs --out");
    }
    s.tdm_record = a.tdm_record;
    if a.programme_record && a.out.is_none() {
        bail!("--programme-record needs --out");
    }
    s.programme_record = a.programme_record;
    let id = eng.add_vfo(s);
    // The hub's outbound beside the pool, read for its burst plan.
    let plan_vfo = match &a.plan_from {
        Some(spec) => {
            if kind != DecoderKind::ReturnPool {
                bail!("--plan-from goes with --decoder pool");
            }
            let parts: Vec<&str> = spec.split(':').map(str::trim).collect();
            let (off, bw, outbound) = match parts[..] {
                [o, b] => (
                    o.parse::<f64>().ok(),
                    b.parse::<f64>().ok(),
                    DecoderKind::Dvbs2Ts,
                ),
                [o, b, "ip"] => (
                    o.parse::<f64>().ok(),
                    b.parse::<f64>().ok(),
                    DecoderKind::Dvbs2Ip,
                ),
                [o, b, "ts"] => (
                    o.parse::<f64>().ok(),
                    b.parse::<f64>().ok(),
                    DecoderKind::Dvbs2Ts,
                ),
                _ => (None, None, DecoderKind::Dvbs2Ts),
            };
            let (Some(off), Some(bw)) = (off, bw) else {
                bail!("--plan-from `{spec}`: want OFFSET_HZ:BW_HZ, or OFFSET_HZ:BW_HZ:ip");
            };
            let mut o = VfoSettings::new("outbound", off, bw, outbound);
            o.voice_auto = false;
            Some(eng.add_vfo(o))
        }
        None => None,
    };

    let t0 = Instant::now();
    let mut last_line = Instant::now();
    let mut ended_at: Option<Instant> = None;
    // --wireshark: Wireshark has been fed, so its closing ends the run.
    let mut wireshark_fed = false;
    loop {
        std::thread::sleep(Duration::from_millis(200));
        let front = eng.front();
        if let SourceState::Failed(e) = &front.state {
            bail!("source failed: {e}");
        }
        if matches!(front.state, SourceState::Ended) && ended_at.is_none() {
            ended_at = Some(Instant::now());
        }
        let st = eng.vfo_status(id);
        if a.wireshark {
            let ip = st
                .as_ref()
                .and_then(|s| s.fec.as_ref())
                .and_then(|f| f.gse.as_ref());
            // BGAN's carve is fed by the VFO itself, not the FEC worker.
            let bgan = st.as_ref().and_then(|s| s.bgan.as_ref());
            if let Some(e) = ip
                .and_then(|g| g.wireshark_error.as_ref())
                .or(bgan.and_then(|b| b.wireshark_error.as_ref()))
            {
                bail!("{e}");
            }
            let feeding = ip.is_some_and(|g| g.wireshark.is_some())
                || bgan.is_some_and(|b| b.wireshark.is_some());
            if wireshark_fed && !feeding && ended_at.is_none() {
                println!("Wireshark closed");
                ended_at = Some(Instant::now());
            }
            wireshark_fed |= feeding;
        }
        let every = Duration::from_secs(if live { 30 } else { 2 });
        if last_line.elapsed() >= every {
            if let Some(st) = &st {
                let rec = st
                    .fec
                    .as_ref()
                    .filter(|_| a.record_on_activity)
                    .map(|f| format!(" · {} recordings", f.raw_triggered))
                    .unwrap_or_default();
                // The VFO's own thread: its time over the signal's (over
                // 100 % it falls behind and drops blocks, in real time).
                println!(
                    "[{:5.1} s] {}{rec} · CPU {:.0} %{}",
                    t0.elapsed().as_secs_f64(),
                    st.message,
                    100.0 * st.load,
                    if st.dropped > 0 {
                        format!(" · {} blocks dropped", st.dropped)
                    } else {
                        String::new()
                    }
                );
                if let Some(b) = st.pool.as_ref().and_then(|p| p.bursts.as_deref()) {
                    println!("        {}", bursts_line(b));
                }
                if let Some(b) = st.pool.as_ref().and_then(|p| p.inroutes.as_deref()) {
                    println!("        {}", inroutes_line(b));
                }
            }
            if let Some(o) = plan_vfo.and_then(|o| eng.vfo_status(o))
                && !live
            {
                println!("        outbound: {}", o.message);
            }
            last_line = Instant::now();
        }
        if a.seconds.is_some_and(|s| t0.elapsed().as_secs_f64() >= s) && ended_at.is_none() {
            ended_at = Some(Instant::now());
        }
        // A file that ended: wait until the decoder has worked through
        // everything it was given. Live (or stopped by --seconds): give the
        // FEC thread a moment.
        let file_ended = matches!(front.state, SourceState::Ended);
        if ended_at.is_some_and(|t| file_ended || t.elapsed() >= Duration::from_secs(3)) {
            let settled = !file_ended || wait_settled(&eng, SETTLE_CAP);
            if !settled {
                println!(
                    "(stopped waiting after {} s: the decoder is still {} blocks or frames behind)",
                    SETTLE_CAP.as_secs(),
                    eng.pending_work()
                );
            }
            if let Some(o) = plan_vfo.and_then(|o| eng.vfo_status(o)) {
                println!("\n== outbound: {}", o.message);
                if let Some(p) = o
                    .fec
                    .as_ref()
                    .and_then(|f| f.ts.as_ref())
                    .and_then(|t| t.rcs.as_ref())
                    .and_then(|r| r.plan.as_ref())
                {
                    print_plan(p);
                }
                if let Some(h) = o
                    .fec
                    .as_ref()
                    .and_then(|f| f.gse.as_ref())
                    .and_then(|g| g.hub.as_deref())
                {
                    print_hub(h);
                }
            }
            match eng.vfo_status(id) {
                Some(st) => report(&st),
                None => println!("no status from the VFO"),
            }
            close_or_discard(&eng, settled);
            return Ok(());
        }
    }
}

/// Stop the VFOs before leaving. Whatever is still queued is not wanted
/// now. Normally wait for each decoder to be dropped: the process exits right
/// after, and a decoder still closing its files then (a pcap or payload
/// recording) loses the tail its buffers hold. A decoder still far behind
/// (`settled` false) may be deep in a search: leave without it.
pub(crate) fn close_or_discard(eng: &Engine, settled: bool) {
    if settled {
        eng.close_vfos();
    } else {
        eng.discard_vfos();
    }
}

/// Longest wait, after a file ends, for the decoders to catch up.
pub(crate) const SETTLE_CAP: Duration = Duration::from_secs(120);

/// After a file's end, wait until every VFO has worked through what it was
/// given, then a status tick more so the reports show the last of it.
/// `false` when `cap` ran out first. Notes progress every 10 s.
pub(crate) fn wait_settled(eng: &Engine, cap: Duration) -> bool {
    let t0 = Instant::now();
    let mut note = Instant::now();
    let mut since: Option<Instant> = None;
    loop {
        if eng.settled() {
            // Rust note: `get_or_insert_with` fills the Option the first
            // time and returns what is there after.
            if since.get_or_insert_with(Instant::now).elapsed() >= Duration::from_millis(600) {
                return true;
            }
        } else {
            since = None;
        }
        if t0.elapsed() >= cap {
            return false;
        }
        if note.elapsed() >= Duration::from_secs(10) {
            println!(
                "… still decoding ({} blocks or frames queued)",
                eng.pending_work()
            );
            note = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A TDMA channel's code search, in words.
pub(crate) fn tdma_code_text(v: &decsat_engine::tdma::CodeView, layout: bool) -> String {
    match v.code {
        Some(code) => format!(
            "{} (its parity check holds in {:.0} % of the bursts' data)",
            code.name(),
            100.0 * v.fit
        ),
        None if v.given_up => format!(
            "no rate-1/2 convolutional code up to K = 10 in the bursts' data ({} looks)",
            v.looks
        ),
        None if !layout => "waiting for the layout (the bursts' data, their phase known)".into(),
        None => format!("looking ({} coded bits, {} looks)", v.bits, v.looks),
    }
}

pub(crate) fn report(st: &VfoStatus) {
    println!("\n== {}", st.message);
    if let Some(c) = &st.carrier {
        println!(
            "carrier: {} {}, {}, offset {:+.0} Hz",
            c.modulation.name(),
            if c.locked { "locked" } else { "not locked" },
            c.snr_text(),
            c.offset_hz
        );
    }
    if let Some(rs) = st.symbol_rate {
        println!("symbol rate: {:.1} S/s", rs);
    }
    if let Some(id) = &st.identification {
        println!("identify: {}", id.summary());
        if let Some(p) = &id.frame_structure {
            println!(
                "frames: {} (over {} frames, {:.0}× the noise)",
                p.describe(),
                p.frames,
                p.prominence
            );
        }
    }
    if let Some(t) = &st.text {
        print_bit_text("text", t);
    }
    if let Some(t) = &st.tdma {
        print_tdma(t);
    }
    if let Some(p) = &st.pool {
        print_pool(p);
    }
    if let Some(v) = &st.is19 {
        print_is19(v);
    }
    if let Some(v) = &st.beacon {
        print_beacon(v);
    }
    if let Some(v) = &st.gmr2 {
        print_gmr2(v);
    }
    if let Some(v) = &st.stdc {
        print_stdc(v);
    }
    if let Some(v) = &st.p3 {
        print_p3(v);
    }
    if let Some(v) = &st.hs {
        print_hs(v);
    }
    if let Some(v) = &st.barker {
        print_barker(v);
    }
    if let Some(c) = &st.cid {
        use decsat_engine::cid::{guid_mac, guid_text, guid_vendor};
        let s = &c.stats;
        println!(
            "dvb-cid: {:.0} kchip/s, code {}, {} searches, {:+.1} Hz, {:.1} dB a bit, {} bits, {} frames ({} failed){}",
            c.chip_rate / 1e3,
            if s.acquired { "found" } else { "not found" },
            s.searches,
            s.offset_hz,
            s.snr_db,
            s.bits,
            s.frames,
            s.bad_frames,
            if c.wide_enough {
                ""
            } else {
                " — VFO narrower than the CID's band"
            }
        );
        let r = &s.report;
        if let Some(g) = r.guid {
            println!("  identifier {}", guid_text(g));
            if let Some(m) = guid_mac(g) {
                match guid_vendor(g) {
                    Some(v) => println!("  MAC {m} ({v})"),
                    None => println!("  MAC {m}"),
                }
            }
        }
        if let (Some(lat), Some(lon)) = (r.latitude(), r.longitude()) {
            println!("  position {lat:.5}, {lon:.5}");
        }
        if let Some(t) = r.telephone() {
            println!("  telephone {t}");
        }
        if let Some(t) = r.user_text() {
            println!("  text \"{t}\"");
        }
    }
    if let Some(sf) = st.superframes.filter(|s| s.found()) {
        println!("super-frames: {}", sf.summary());
    }
    let Some(f) = &st.fec else { return };
    // DVB-S2: what the FEC made of the frames, and the latest BBHEADER.
    if f.frames > 0 || f.last_header.is_some() {
        println!(
            "s2 fec: {} frames, {} good, {} BCH failed, {} header CRC failed, {} dropped, \
             LDPC {:.1} iterations a frame{}",
            f.frames,
            f.ok,
            f.bch_failed,
            f.crc_failed,
            f.dropped,
            f.iterations as f64 / f.frames.max(1) as f64,
            f.es_n0_db
                .map(|e| format!(", Es/N0 {e:.1} dB from the known symbols"))
                .unwrap_or_default()
        );
        let mc: Vec<String> = f
            .per_modcod
            .iter()
            .map(|(&m, &(good, total))| format!("{} {good}/{total}", decsat_core::modcod_name(m)))
            .collect();
        if !mc.is_empty() {
            println!("  by MODCOD: {}", mc.join(" · "));
        }
        if let Some(h) = &f.last_header {
            println!(
                "  BBHEADER: {}, {}, {}{}{}, ISI {}, UPL {} bits, DFL {} bits, SYNC {:02x}h, \
                 SYNCD {}{}",
                h.format.label(),
                if h.single_stream {
                    "single stream"
                } else {
                    "multiple streams"
                },
                if h.ccm { "CCM" } else { "ACM/VCM" },
                if h.issyi { ", ISSY" } else { "" },
                if h.npd { ", NPD" } else { "" },
                h.isi,
                h.upl,
                h.dfl,
                h.sync,
                h.syncd,
                if h.high_efficiency {
                    ", high-efficiency mode"
                } else {
                    ""
                }
            );
        }
        if let Some(r) = f.roll_off {
            let low = matches!(
                r,
                decsat_core::RollOff::R15 | decsat_core::RollOff::R10 | decsat_core::RollOff::R05
            );
            println!(
                "  roll-off {:.2}{}",
                r.as_f64(),
                if low {
                    " (S2X low range: RO alternates with 11)"
                } else {
                    ""
                }
            );
        }
        for v in &f.streams {
            print_stream(v, f.streams.len() > 1);
        }
        if f.ts_frames > 0 {
            println!("  {} TS-mode frames", f.ts_frames);
        }
        if f.payload_bps > 0.0 {
            println!("  payload {:.1} kbit/s (DFL)", f.payload_bps / 1e3);
        }
        if let Some(g) = &f.gse {
            if let Some(h) = &g.hem {
                println!(
                    "  gse-hem: {} packets ({} rebuilt from slices), {} resyncs, {} mismatches",
                    h.packets, h.joined, h.resyncs, h.mismatches
                );
            }
            if g.trailers > 0 {
                println!(
                    "  vendor CRC-32 at the end of the data field (over BBHEADER and field, \
                     from 0): {} frames",
                    g.trailers
                );
            }
            for v in &g.variants {
                let s = &v.stats;
                if s.packets + s.errors > 0 {
                    println!(
                        "  gse {:?}: {} packets ({} whole, {} start, {} middle, {} end, {} padding), \
                         {} errors, {} reassembled, CRC {} ok / {} bad{}, {} IP",
                        v.variant,
                        s.packets,
                        s.whole,
                        s.start,
                        s.middle,
                        s.end,
                        s.padding,
                        s.errors,
                        s.reassembled,
                        s.crc_ok,
                        s.crc_bad,
                        if s.vouched > 0 {
                            format!(" / {} by the frame CRC", s.vouched)
                        } else {
                            String::new()
                        },
                        v.ip_packets
                    );
                }
            }
            if !g.other_protocols.is_empty() {
                let p: Vec<String> = g
                    .other_protocols
                    .iter()
                    .map(|(t, n)| format!("{t:04x}h ×{n}"))
                    .collect();
                println!("  non-IP PDUs by protocol type: {}", p.join(", "));
                if let Some(h) = g.other_entropy {
                    println!(
                        "  non-IP PDU bytes: {h:.2} bits/byte{}",
                        if g.other_encrypted {
                            " (random: encrypted)"
                        } else {
                            ""
                        }
                    );
                }
            }
            if let Some(h) = &g.hub {
                print_hub(h);
            }
            if let Some(r) = &g.rcs2 {
                print_rcs2(r);
            }
        }
    }
    if let Some(t) = &f.tpc {
        println!(
            "tpc: {}UW {}{}, {}, structure {}, fit {:.0} %, {} frames ({} decoded, {} failed), BER {:.2e}, {} slips, {} UW misses{}",
            t.code.map_or(String::new(), |c| format!("{}, ", c.name())),
            if t.uw_locked { "found" } else { "not found" },
            t.uw.as_deref().map_or(String::new(), |u| format!(" ({u})")),
            t.orientation.as_deref().unwrap_or("-"),
            t.structure.as_deref().unwrap_or("not identified"),
            t.fit * 100.0,
            t.frames,
            t.decoded,
            t.failed,
            t.channel_ber(),
            t.slips,
            t.uw_misses,
            t.overhead
                .map_or(String::new(), |o| format!(", overhead {o:06X}h"))
        );
    }
    if let Some(r) = &f.modem_rates {
        println!(
            "modem throughput: FEC {:.2} frames/s, {:.2} kbit/s information; EDMAC {:.2} frames/s, {:.2} kbit/s user (including idle)",
            r.fec_frames_per_second,
            r.information_bps / 1e3,
            r.edmac_frames_per_second,
            r.user_bps / 1e3
        );
    }
    if let Some(u) = &f.uw {
        println!(
            "framing: {} · UW {} · {} frames, {} missed, {} slips, {} relocks",
            u.describe(),
            u.uw,
            u.frames,
            u.misses,
            u.slips,
            u.losses
        );
        if let Some(r) = &u.reference {
            println!(
                "reference: frame {} of the superframe · {} · {} unlike copies left out",
                r.phase,
                r.describe(),
                r.unlike
            );
        }
    }
    if let Some(v) = &f.viterbi {
        println!(
            "viterbi: rate {}, {}, channel BER {:.2e}, {} bits, {} searches, {} relocks, {} turns followed",
            v.rate.map_or("not found", |r| r.name()),
            v.orientation.as_deref().unwrap_or("-"),
            v.channel_ber,
            v.bits,
            v.searches,
            v.losses,
            v.turns
        );
    }
    if f.k7_stopped {
        println!("viterbi: the K = 7 search stopped (no rate fitted)");
    }
    // (The rate-½ search's line only when the K = 7 code has not locked.)
    if let Some(c) = f
        .conv
        .as_ref()
        .filter(|_| f.viterbi.as_ref().is_none_or(|v| v.rate.is_none()))
    {
        match c.code {
            Some(code) => println!(
                "conv: {}, {}, channel BER {:.2e}, {} bits, {} looks, {} relocks, {} turns followed",
                code.name(),
                c.orientation.as_deref().unwrap_or("-"),
                c.channel_ber,
                c.bits,
                c.searches,
                c.losses,
                c.turns
            ),
            None if c.gave_up => println!(
                "conv: no rate-1/2 convolutional code up to K = 10 in {} looks",
                c.searches
            ),
            None => println!("conv: looking for a rate-1/2 code ({} looks)", c.searches),
        }
    }
    if let Some(t) = &f.fastlink {
        println!(
            "fastlink: sync {}, {}, {} frames, {} codewords ({} decoded, {} failed), BER {:.2e}, {} slips, {} sync misses",
            if t.locked { "found" } else { "not found" },
            t.orientation.as_deref().unwrap_or("-"),
            t.frames,
            t.codewords,
            t.decoded,
            t.failed,
            t.channel_ber(),
            t.slips,
            t.uw_misses
        );
    }
    if let Some(p) = &f.payload {
        print_payload(p);
    }
    if let Some(r) = &f.radar {
        print_radar(&r.radar);
        if let Some((p, n)) = &r.log {
            println!("  logged {n} track reports to {}", p.display());
        }
        if let Some(e) = &r.error {
            println!("  log: {e}");
        }
    }
    if let Some(t) = &f.fast_tdm {
        print_fast_tdm(t);
    }
    if let Some(t) = &f.tdm {
        print_tdm(t);
    }
    if let Some(p) = &f.programme {
        print_programme(p);
    }
    if let Some(e) = &f.e1 {
        if let Some((n, lost)) = e.packets {
            println!("e1: {n} timeslot packets · {lost} lost");
        } else {
            println!(
                "e1: {} · {} frames · {} FAS errors · {} losses{}",
                if e.stats.locked {
                    "aligned"
                } else {
                    "not aligned"
                },
                e.stats.frames,
                e.stats.fas_errors,
                e.stats.losses,
                if e.stats.cas { " · CAS" } else { "" }
            );
        }
        println!("  {}", e.source);
        if let Some((p, n)) = &e.record_file {
            println!("  recorded to {} ({n} bytes)", p.display());
        }
        for (ts, name) in &e.rows {
            let ts = *ts as usize;
            let db = e.levels_db.get(ts).copied().unwrap_or(f32::NEG_INFINITY);
            if db > -60.0 {
                use decsat_modem::e1::Coding;
                let voice = e.voice.get(ts).map_or(&[][..], Vec::as_slice);
                let note = match e.coding.get(ts).copied().unwrap_or_default() {
                    _ if !voice.is_empty() => {
                        let lanes: Vec<String> = voice
                            .iter()
                            .map(|(b, talking)| {
                                format!(
                                    "bits {b}–{} {}",
                                    b + 1,
                                    if *talking { "speaking" } else { "silent now" }
                                )
                            })
                            .collect();
                        format!(" · G.728 voice in {} (recorded decoded)", lanes.join(", "))
                    }
                    Coding::SubRate(m) => format!(
                        " · not G.711: only bits {} change (sub-rate channels or compressed voice)",
                        Coding::bits_text(m)
                    ),
                    Coding::Steady => " · steady (idle pattern or tone)".into(),
                    _ => String::new(),
                };
                println!("  {name}: {db:6.1} dBFS{note}");
            }
        }
    }
    if let Some(t) = &f.text {
        print_bit_text("data text", t);
    }
    if let Some(g) = &f.gse {
        println!(
            "ip: {} packets, {} flows, {:.1} kbit/s",
            g.packets,
            g.flows,
            g.ip_bps / 1e3
        );
        if let Some(l) = &g.link {
            println!("  via {l}");
        }
        for fl in g.top.iter().take(8) {
            println!(
                "  {} -> {}: {} packets, {} bytes{}",
                fl.src,
                fl.dst,
                fl.packets,
                fl.bytes,
                if fl.encrypted() {
                    " (encrypted: UDP checksums fail)"
                } else {
                    ""
                }
            );
        }
        if g.encrypted_flows > 0 {
            println!(
                "  {} flows encrypted in transit (UDP checksums fail, IP headers and FCS hold)",
                g.encrypted_flows
            );
        }
        for (group, port, sdp) in &g.stations {
            println!(
                "  station \"{}\" at {group}:{port} ({})",
                sdp.name.as_deref().unwrap_or("no name"),
                sdp.codec().label()
            );
        }
        for a in &g.audio {
            println!("  audio: {} ({:?})", a.name(), a.codec);
        }
        for u in &g.udp_ts {
            println!(
                "  mpeg-ts in udp: {} from {}, {}, {} packets, {:.1} kbit/s{}",
                u.dst,
                u.src,
                u.header.describe(),
                u.packets,
                u.bps / 1e3,
                if g.udp_ts_taken == Some(u.dst) {
                    " (taken)"
                } else {
                    ""
                }
            );
        }
        for st in &g.radar_stations {
            crate::pcap::print_station(st, false);
        }
        if let Some(r) = &g.radio {
            crate::pcap::print_radio(r);
        }
        print_terminals(g);
        print_byte_text("ip text", &g.text);
    }
    if let Some(t) = &f.ts {
        let isi = match (f.ts_isi, &t.from_udp) {
            (_, Some(u)) => format!(" (UDP {})", u.dst),
            (Some(i), None) if f.streams.len() > 1 => format!(" (ISI {i})"),
            _ => String::new(),
        };
        println!("ts{isi}: {} packets, {} CC errors", t.packets, t.cc_errors);
        for p in &t.report.programmes {
            println!("  programme {:?}", p.name);
        }
        for u in &t.report.uplink_ids {
            println!("  uplink ID: {}", u.summary());
        }
        if let Some(r) = &t.rcs {
            print_rcs(r);
        }
        print_byte_text("ts text", &t.text);
    }
}

/// The VFO as a return pool: its carriers over time, its grid.
/// The live burst demodulator in a line.
fn bursts_line(b: &decsat_engine::tdma::pool_bursts::BurstsView) -> String {
    match (b.from, b.timing) {
        (Some(from), Some(t)) => format!(
            "bursts by VFO {from}'s plan (lead {:.1} ms, zero {:+.1} kHz): {:.0}/s, {} of {} \
             cut ok ({:.1} %), {} late, {} let go, {} not tried ({} rates searched out, {} \
             codes let be); demodulator {:.2} s a second on {} workers; taken up {}×, \
             zero trimmed {:+.0} Hz, start {:+.1} µs",
            t.lead_s * 1e3,
            b.offset_hz / 1e3,
            b.per_s,
            b.demodulated,
            b.cut,
            100.0 * b.demodulated as f64 / b.cut.max(1) as f64,
            b.late,
            b.dropped,
            b.skipped,
            b.rates_found,
            b.codes_given_up,
            b.load,
            b.workers,
            b.links,
            b.zero_trim_hz,
            b.start_trim_s * 1e6
        ),
        _ => match b.tried {
            Some(t) => format!(
                "bursts: no plan timed yet (best fit {:.2} at a lead of {:.1} ms, {:.2} at any \
                 other)",
                t.corr,
                t.lead_s * 1e3,
                t.next_corr
            ),
            None => "bursts: no outbound's plan lines up with the pool yet".into(),
        },
    }
}

/// The bursts per terminal.
fn print_bursts(b: &decsat_engine::tdma::pool_bursts::BurstsView) {
    println!("  {}", bursts_line(b));
    for t in &b.terminals {
        println!(
            "    terminal {:3}: {:5} of {:5} ok, MER {:4.1} dB, {:+7.2} kHz, {:+6.1} µs, \
             latest {:04X}h {} {:.2} kBd",
            t.id,
            t.demodulated,
            t.cut,
            t.mer_db,
            t.freq_hz / 1e3,
            t.timing_us,
            t.code,
            t.waveform.map_or("?", |w| w.name()),
            t.symbol_rate / 1e3
        );
    }
    if let Some((dir, n)) = &b.recording {
        println!("  {n} bursts written to {}", dir.display());
    }
}

/// A hub's inroute signalling in GSE: its clock, inroutes, plans and the
/// terminals they name.
pub(crate) fn print_hub(h: &decsat_gse::inroute::HubView) {
    println!(
        "hub signalling (GSE 0001h/0004h): {} plans ({:.1} a second), {} clock PDUs{}",
        h.plans,
        h.plans_per_s,
        h.clocks,
        h.clock_ppm.map_or(String::new(), |p| format!(
            ", hub clock {p:+.1} ppm against the receiver"
        ))
    );
    for i in &h.inroutes {
        let table = i.table.map_or("not in the table yet".to_string(), |t| {
            format!(
                "uplink {:.4} MHz, {} slot words",
                t.uplink_hz / 1e6,
                t.slots
            )
        });
        let cfg = i.config.map_or(String::new(), |c| {
            format!(
                ", {} {:.1} kBd ({:.3} on the air), {} symbols a slot of {:.4} ms",
                c.modulation.name(),
                c.symbol_rate / 1e3,
                c.air_rate() / 1e3,
                c.slot_symbols(),
                c.slot_s() * 1e3
            )
        });
        println!(
            "  inroute {:02X}h: {table}{cfg}; {} plans, {} missed, {} slots, {} terminals",
            i.id, i.plans, i.missed, i.slots, i.terminals
        );
    }
    if let Some(l) = h.line {
        println!(
            "  plans arrive on a line to {:.2} ms ({} frames)",
            l.jitter_s * 1e3,
            l.frames
        );
    }
    let busiest: Vec<String> = h
        .terminals
        .iter()
        .take(12)
        .map(|t| format!("{:03X}h {:.1}", t.id, t.per_frame))
        .collect();
    println!(
        "  {} terminals with slots; the busiest (slots a frame): {}",
        h.terminals.len(),
        busiest.join(", ")
    );
}

/// The inroute burst demodulator, in a line.
fn inroutes_line(b: &decsat_engine::tdma::inroute_bursts::InrouteBurstsView) -> String {
    match (b.fit, b.tried) {
        (Some(f), _) => format!(
            "inroutes: {} on the VFO, lead {} frames (owners explain {:.0} % of slot power), {:.0} bursts/s, {} of {} demodulated, {} failed, {} dropped",
            b.carriers.len(),
            f.lead,
            100.0 * f.r2,
            b.per_s,
            b.demodulated,
            b.planned,
            b.failed,
            b.dropped
        ),
        (None, Some(t)) => format!(
            "inroutes: not lined up yet (best lead {} explains {:.0} %, next {:.0} %; {} frame starts)",
            t.lead,
            100.0 * t.r2,
            100.0 * t.next_r2,
            b.silences
        ),
        (None, None) => format!(
            "inroutes: plans heard, lining up ({} frame starts)",
            b.silences
        ),
    }
}

fn print_inroutes(b: &decsat_engine::tdma::inroute_bursts::InrouteBurstsView) {
    println!("  {}", inroutes_line(b));
    if let Some(f) = b.frame_s {
        println!(
            "  frame {:.6} ms on the receiver's clock ({:+.1} ppm), comb fit {:.2}, start trim {:+.1} µs, zero trim {:+.0} Hz, workers {} at {:.0} % of a core",
            f * 1e3,
            (f / decsat_gse::inroute::FRAME_S - 1.0) * 1e6,
            b.map_corr,
            b.start_trim_s * 1e6,
            b.zero_trim_hz,
            b.workers,
            100.0 * b.load
        );
    }
    if let Some(f) = b.fit {
        println!("  a plan applies {:.1} ms after it arrives", f.lead_s * 1e3);
    }
    for c in &b.carriers {
        println!(
            "  inroute {:02X}h at {:+.1} kHz: {} {:.3} kBd, {} slots of {} symbols ({} a burst){}",
            c.inroute,
            c.centre_hz / 1e3,
            c.modulation.name(),
            c.symbol_rate / 1e3,
            c.slots,
            c.slot_symbols,
            c.burst_symbols,
            c.level_db
                .map_or(String::new(), |l| format!(", {l:.1} dB over the noise"))
        );
    }
    println!(
        "  bursts: {} planned, {} cut, {} demodulated, {} failed, {} late, {} dropped, {} of an unread waveform",
        b.planned, b.cut, b.demodulated, b.failed, b.late, b.dropped, b.unknown
    );
    let mut ts: Vec<&decsat_engine::tdma::inroute_bursts::InrouteTerminal> =
        b.terminals.iter().collect();
    ts.sort_by(|a, b| b.demodulated.cmp(&a.demodulated).then(a.id.cmp(&b.id)));
    for t in ts.iter().take(24) {
        println!(
            "    {:03X}h  {:4.1} slots/frame on {:<12} {:6} ok {:5} failed  MER {:5.1} dB  {:+7.0} Hz  {:+6.2} µs  tag {}  {}",
            t.id,
            t.slots_per_frame,
            t.inroutes
                .iter()
                .map(|i| format!("{i:02X}"))
                .collect::<Vec<_>>()
                .join(","),
            t.demodulated,
            t.failed,
            t.mer_db,
            t.freq_hz,
            t.timing_us,
            t.tag.map_or("-".to_string(), |g| format!(
                "{}{}{} ({:.0} %)",
                g[0],
                g[1],
                g[2],
                100.0 * t.tag_share
            )),
            t.level_db
                .map_or(String::new(), |l| format!("{l:.1} dB C/N"))
        );
    }
}

pub(crate) fn print_pool(p: &decsat_engine::tdma::pool::PoolView) {
    println!(
        "pool: {} carriers now{}, {} layout changes ({:.1} a minute) over {:.0} s",
        p.carriers.len(),
        p.span.map_or(String::new(), |(a, b)| format!(
            " in {:+.1}..{:+.1} kHz",
            a / 1e3,
            b / 1e3
        )),
        p.changes,
        p.changes_per_min,
        p.seconds
    );
    match (p.slot_s, p.frame_s) {
        (Some(s), Some(f)) => println!(
            "  grid: {:.3} ms slots, {:.3} ms frame ({:.1} slots), repeat strength {:.2}",
            s * 1e3,
            f * 1e3,
            f / s,
            p.grid_strength
        ),
        (Some(s), None) => println!(
            "  grid: repeats every {:.3} ms, strength {:.2}",
            s * 1e3,
            p.grid_strength
        ),
        _ => println!("  grid: none found yet"),
    }
    if let Some(g) = &p.grid {
        println!(
            "  slots: {} of {:.3} ms, {:.3} ms of the frame left after the last",
            g.slots,
            g.pitch_s * 1e3,
            (g.frame_s - g.slots as f64 * g.pitch_s) * 1e3
        );
    }
    if let Some(b) = &p.bursts {
        print_bursts(b);
    }
    if let Some(b) = &p.inroutes {
        print_inroutes(b);
    }
    let show = |cs: &[decsat_engine::tdma::pool::PoolCarrier]| -> String {
        cs.iter()
            .map(|c| {
                format!(
                    "{:+.0}..{:+.0} ({:.0})",
                    c.lo_hz / 1e3,
                    c.hi_hz / 1e3,
                    c.width_hz() / 1e3
                )
            })
            .collect::<Vec<_>>()
            .join("  ")
    };
    println!("  now (kHz, width): {}", show(&p.carriers));
    for (t, cs) in p.history.iter().rev().take(12).rev() {
        println!("  from {t:6.1} s: {}", show(cs));
    }
}

/// A VSAT hub's DVB-RCS signalling.
fn print_rcs(r: &decsat_ts::rcs::RcsView) {
    use decsat_ts::rcs::{descriptor_name, table_name};
    println!(
        "dvb-rcs: network {} {:?}",
        r.network_id.map_or("?".into(), |n| n.to_string()),
        r.network_name.as_deref().unwrap_or("")
    );
    for f in &r.forward {
        println!(
            "  forward link: {:.5} GHz {}, {}, {:.1} kS/s{}{}, satellite {} at {:.1}°, beam {}, NCC {}",
            f.frequency_hz / 1e9,
            ["H", "V", "L", "R"][f.polarization as usize & 3],
            f.standard_name(),
            f.symbol_rate / 1e3,
            f.isi.map_or(String::new(), |i| format!(", ISI {i}")),
            f.roll_off
                .map_or(String::new(), |a| format!(", roll-off {a:.2}")),
            f.satellite_id,
            f.orbital_deg,
            f.beam_id,
            f.ncc_id
        );
    }
    for l in &r.returns {
        println!(
            "  return link: satellite {}, beam {}, gateway {}, superframe {}",
            l.satellite_id, l.beam_id, l.gateway_id, l.superframe_id
        );
    }
    if let Some(n) = &r.ncr {
        println!(
            "  NCR on PID {:04X}h: {} packets{}{}",
            n.pid,
            n.packets,
            n.interval_s
                .map_or(String::new(), |i| format!(", every {:.1} ms", i * 1e3)),
            n.ppm.map_or(String::new(), |p| format!(", {p:+.1} ppm"))
        );
    }
    if r.tim_status.is_some() {
        let d: Vec<String> = r
            .tim_descriptors
            .iter()
            .map(|&t| format!("{} ({t:02X}h)", descriptor_name(t)))
            .collect();
        let flags = r.tim_flags();
        println!(
            "  broadcast TIM: {}; {}",
            if flags.is_empty() {
                "network status normal".to_string()
            } else {
                flags.join(", ")
            },
            d.join(", ")
        );
    }
    for sf in &r.superframes {
        println!(
            "  superframe {}: {:.5} GHz, {:.2} ms, {} frames",
            sf.id,
            sf.centre_hz / 1e9,
            sf.duration_s * 1e3,
            sf.frames.len()
        );
    }
    for t in &r.timeslots {
        println!(
            "  timeslot type {}: {:.1} kS/s {} {} {}, {}",
            t.id,
            t.symbol_rate / 1e3,
            t.modulation_name(),
            if t.turbo { "turbo" } else { "K=7" },
            t.rate_name(),
            t.payload_name()
        );
    }
    for (pid, t) in &r.declared_missing {
        println!("  declared, not sent: {} on PID {pid:04X}h", table_name(*t));
    }
    for (id, t) in &r.tables {
        println!(
            "  table {id:02X}h {}: PID {:04X}h, {} sections{}, {} B",
            table_name(*id),
            t.pid,
            t.sections,
            t.interval_s()
                .map_or(String::new(), |s| format!(" every {:.1} ms", s * 1e3)),
            t.last_len
        );
    }
    if let Some(p) = &r.plan {
        print_plan(p);
    }
    if let Some(r2) = &r.rcs2 {
        print_rcs2(r2);
    }
}

/// DVB-RCS2's frame types, transmission types and burst time plans.
fn print_rcs2(r: &decsat_ts::rcs2::Rcs2View) {
    use decsat_ts::rcs2::{content_name, format_class_name};
    println!(
        "DVB-RCS2 return link{}: {} burst time plans, {} timeslots to {} terminals, {} random access{}",
        r.network_id
            .map_or(String::new(), |n| format!(" (network {n}, GSE)")),
        r.plans,
        r.assigned,
        r.terminals,
        r.random_access_slots,
        if r.unplaced > 0 {
            format!(", {} not placed", r.unplaced)
        } else {
            String::new()
        }
    );
    if r.ncr_packets > 0 {
        println!("  NCR in GSE: {} packets", r.ncr_packets);
    }
    for sf in &r.superframes {
        println!(
            "  superframe {}: {:.5} GHz, {:.2} ms, {} frames",
            sf.id,
            sf.centre_hz / 1e9,
            sf.duration_s * 1e3,
            sf.frames.len()
        );
    }
    for f in &r.frame_types {
        println!(
            "  frame type {}: {:.2} ms, {}, {} BTUs of {:.3} ms on {} carriers of {:.1} kHz ({:.1} kBd), {} sections",
            f.id,
            f.duration_s * 1e3,
            format_class_name(f.format_class),
            f.time_units,
            f.btu_s * 1e3,
            f.grids_hz.len(),
            f.btu_bandwidth_hz / 1e3,
            f.btu_symbol_rate / 1e3,
            f.sections.len()
        );
    }
    for t in &r.tx_types {
        println!(
            "  tx type {}: {}, {}",
            t.id,
            content_name(t.content),
            t.describe()
        );
    }
    for (id, t) in &r.tables {
        println!(
            "  GSE table {id:02X}h {}: {} tables{}, version {}, {} B",
            decsat_ts::rcs::table_name(*id),
            t.tables,
            t.interval_s()
                .map_or(String::new(), |s| format!(" every {:.1} ms", s * 1e3)),
            t.version,
            t.last_len
        );
    }
}

/// A Newtec hub's burst plan (D1h).
fn print_plan(p: &decsat_ts::newtec::PlanView) {
    println!(
        "  burst plan (D1h): {} frames{}, {} slots{}, {:.1} bursts a frame, {} terminals{}{}",
        p.frames,
        p.period_s
            .map_or(String::new(), |s| format!(" of {:.3} ms", s * 1e3)),
        p.slots,
        p.period_s.map_or(String::new(), |s| format!(
            " of {:.3} ms",
            s * 1e3 / f64::from(p.slots.max(1))
        )),
        p.bursts_per_frame,
        p.terminals.len(),
        p.span.map_or(String::new(), |(a, b)| format!(
            ", bursts in {:.1}–{:.1} kHz of the plan ({:.0} % handed out)",
            a / 1e3,
            b / 1e3,
            p.load * 100.0
        )),
        if p.missed > 0 {
            format!(", {} frames missed", p.missed)
        } else {
            String::new()
        }
    );
    if let Some(c) = &p.clock {
        println!(
            "    arrivals ±{:.1} ms about their line ({} of {} frames on it)",
            c.jitter_s * 1e3,
            c.frames,
            c.frames + c.outliers
        );
    }
    for w in p.widths.iter().filter(|w| w.bursts >= 20) {
        // The symbol rate as measured on 172B, or estimated from the width.
        let rate = match w.rate {
            Some(r) => format!(
                ", {:.2} kBd {} ({} symbols)",
                r.symbol_rate_hz / 1e3,
                r.waveform.name(),
                r.periods.saturating_sub(decsat_ts::newtec::BURST_SHORTFALL)
            ),
            None => format!(", ≈{:.0} kBd from its width", w.symbol_rate_hz / 1e3),
        };
        println!(
            "    code {:04X}h: {} slot{} × {:.2} kHz{}{} ({} bursts, {} pairs{})",
            w.code,
            w.slots,
            if w.slots == 1 { "" } else { "s" },
            w.width_hz / 1e3,
            rate,
            if w.centre_hz.abs() >= 5e3 {
                format!(", centred {:+.1} kHz off its frequency", w.centre_hz / 1e3)
            } else {
                String::new()
            },
            w.bursts,
            w.pairs,
            if w.direct { "" } else { ", via a neighbour" }
        );
    }
    for t in &p.terminals {
        println!(
            "    terminal {:3}: {:5.1} bursts/s, {:4.1} % of the plan, at {:.1}–{:.1} kHz, mostly {:04X}h ({} slot{}{}){}",
            t.id,
            t.per_s,
            t.share * 100.0,
            t.lo_hz / 1e3,
            t.hi_hz / 1e3,
            t.code,
            t.slots,
            if t.slots == 1 { "" } else { "s" },
            t.width_hz
                .map_or(String::new(), |w| format!(" × {:.1} kHz", w / 1e3)),
            t.extra.map_or(String::new(), |x| format!(", level {x}"))
        );
    }
}

/// One input stream of a DVB-S2/S2X carrier.
fn print_stream(v: &decsat_engine::StreamView, multi: bool) {
    let isi = if multi {
        format!("ISI {}", v.isi)
    } else {
        "single stream".into()
    };
    let mut flags = Vec::new();
    if v.issyi {
        flags.push("ISSY");
    }
    if v.npd {
        flags.push(if v.content.is_ts() {
            "null-packet deletion"
        } else {
            "GSE-Lite"
        });
    }
    if v.hem {
        flags.push("high-efficiency mode");
    }
    let modcods: Vec<String> = v
        .modcods
        .iter()
        .rev()
        .map(|(&m, &n)| format!("{} ×{n}", decsat_core::modcod_name(m)))
        .collect();
    println!(
        "  stream {isi}: {}{}, {} frames, {:.1} kbit/s, {}",
        v.content.label(),
        if flags.is_empty() {
            String::new()
        } else {
            format!(" ({})", flags.join(", "))
        },
        v.frames,
        v.bps / 1e3,
        modcods.join(", ")
    );
    if v.content.is_ts() {
        println!(
            "    ts: {} packets, {} CRC-8 failed, {} PIDs{}",
            v.ts_packets,
            v.ts_crc_errors,
            v.ts_pids,
            if v.ts_primary { " (shown below)" } else { "" }
        );
    }
}

/// A GSE label as text: a MAC, 3 bytes, or broadcast.
pub(crate) fn label_text(l: &decsat_gse::Label) -> String {
    match l {
        decsat_gse::Label::None => "broadcast".into(),
        decsat_gse::Label::Three(b) => format!("{:02x}{:02x}{:02x}", b[0], b[1], b[2]),
        decsat_gse::Label::Six(b) => b
            .iter()
            .map(|x| format!("{x:02x}"))
            .collect::<Vec<_>>()
            .join(":"),
    }
}

/// The GSE labels (terminals, on a hub's outbound) and the MODCODs the hub
/// sends each of them.
fn print_terminals(g: &decsat_engine::GseView) {
    if g.labels < 2 {
        return;
    }
    println!(
        "terminals: {} GSE labels, the busiest (bytes, MODCODs by share, addresses):",
        g.labels
    );
    for t in g.terminals.iter().take(12) {
        let total = t.stats.bytes.max(1) as f64;
        let mut mc: Vec<(&u8, &u64)> = t.stats.modcods.iter().collect();
        mc.sort_by(|a, b| b.1.cmp(a.1));
        let mc: Vec<String> = mc
            .iter()
            .take(3)
            .map(|&(&m, &b)| {
                format!(
                    "{} {:.0} %",
                    decsat_core::modcod_name(m),
                    100.0 * b as f64 / total
                )
            })
            .collect();
        let addrs: Vec<String> = t.stats.addrs.iter().map(|a| a.to_string()).collect();
        println!(
            "  {:<17} {:>10} B  {:>6} PDUs  {}{}",
            label_text(&t.label),
            t.stats.bytes,
            t.stats.pdus,
            mc.join(", "),
            if addrs.is_empty() {
                String::new()
            } else {
                format!("  → {}", addrs.join(" "))
            }
        );
    }
}

fn print_bit_text(what: &str, t: &decsat_engine::TextView) {
    match &t.best {
        Some(how) => {
            println!("{what}: read as {how}");
            for s in t.strings.iter().rev().take(12) {
                println!("  {s}");
            }
        }
        None => println!(
            "{what}: nothing stands out ({} bytes, {} readings)",
            t.bytes, t.readings
        ),
    }
    for (how, s) in t.candidates.iter().take(5) {
        println!("  candidate {s:?}  [{how}]");
    }
}

fn print_byte_text(what: &str, t: &decsat_engine::ByteTextView) {
    if t.repeated.is_empty() && t.recent.is_empty() {
        return;
    }
    println!("{what}:");
    for (s, n) in t.repeated.iter().take(10) {
        println!("  ×{n:<4} {s}");
    }
    for s in t.recent.iter().take(10) {
        println!("  … {s}");
    }
}

/// The payload stage's report.
pub(crate) fn print_payload(p: &decsat_modem::payload::PayloadStats) {
    println!(
        "payload: {} ({} frames looked at; HDLC {} good / {} bad; TS {})",
        p.found.as_deref().unwrap_or("not recognised"),
        p.probed,
        p.hdlc_good,
        p.hdlc_bad,
        p.ts_packets
    );
    if let Some(e) = &p.paradise {
        println!(
            "  paradise framing: {}, {} groups, {} FAW errors, {} losses, ESC busy {:.1} %",
            if e.locked { "aligned" } else { "searching" },
            e.groups,
            e.faw_errors,
            e.losses,
            100.0 * e.esc_busy as f64 / e.groups.max(1) as f64
        );
    }
    if let Some(e) = &p.ibs {
        let hex = |v: &[u8; 4]| v.map(|b| format!("{b:02x}")).join(" ");
        println!(
            "  ibs framing: {}, {} frames, {} misaligned, {} losses, overhead cycle {}, service bits {}",
            if e.locked { "aligned" } else { "searching" },
            e.frames,
            e.misaligned,
            e.losses,
            hex(&e.cycle),
            hex(&e.varying)
        );
    }
    if let Some(e) = &p.edmac {
        println!(
            "  {} framing ({} bits): {}{}, {} frames, {} user bits, {} with their fixed bits wrong, {} losses",
            e.mode.name(),
            e.mode.frame_bits(),
            if e.locked { "aligned" } else { "searching" },
            if e.inverted { " (inverted)" } else { "" },
            e.frames,
            e.user_bits,
            e.misses,
            e.losses
        );
        println!(
            "  user descrambler: {}; HDLC {} flags ({} idle), {} valid packets, {} rejected",
            p.edmac_descrambler.as_deref().unwrap_or("not established"),
            p.hdlc_flags,
            p.hdlc_idle_flags,
            p.hdlc_good,
            p.hdlc_bad
        );
    }
    if let Some(k) = &p.packets {
        println!(
            "  packet blocks: {}{}, {} blocks ({} bad words, {} losses) · {} whole Ethernet frames, \
             {} compressed rebuilt, {} compressed not rebuilt, {} before their context, \
             {} UDP checksums failed, {} bad ({} pointer, {} start, {} too long), \
             {} one-byte packets, {} bytes of errors between packets · {} contexts",
            if k.locked { "aligned" } else { "searching" },
            if k.inverted { " (inverted)" } else { "" },
            k.blocks,
            k.bad_words,
            k.losses,
            k.frames,
            k.rebuilt,
            k.not_rebuilt,
            k.no_context,
            k.checksum_failed,
            k.bad,
            k.bad_pointer,
            k.bad_start,
            k.too_long,
            k.short,
            k.idle_errors,
            k.contexts
        );
    }
    if let Some(b) = &p.bsc {
        println!(
            "  bsc: {} blocks with a good BCC ({}), {} bad, line {}",
            b.blocks,
            b.bcc.map_or("-", |c| c.describe()),
            b.bad,
            if b.inverted { "inverted" } else { "upright" }
        );
    }
    if let Some(s) = &p.slots {
        let ch: Vec<String> = (1..32u8)
            .filter(|c| s.channels >> c & 1 == 1)
            .map(|c| format!("{:02x}h", decsat_modem::slotpkt::channel_byte(c)))
            .collect();
        println!(
            "  timeslot packets: {} packets ({} carrying timeslots), {} lost, channels {}",
            s.packets,
            s.slot_packets,
            s.lost,
            if ch.is_empty() {
                "none yet".into()
            } else {
                ch.join(", ")
            }
        );
    }
}

/// A radar track feed: its counts, then the tracks, nearest first.
pub(crate) fn print_radar(v: &decsat_modem::radar::RadarView) {
    use decsat_modem::radar::tod_string;
    println!(
        "radar: {} messages · {} track reports · {} scans{} · {} sector jumps · {} other texts{}",
        v.messages,
        v.reports,
        v.scans,
        v.scan_secs.map_or(String::new(), |s| format!(
            " of {s:.3} s ({:.1} rpm)",
            60.0 / s
        )),
        v.sector_jumps,
        v.unknown,
        v.tod.map_or(String::new(), |t| format!(
            " · last at {} UTC",
            tod_string(t)
        ))
    );
    if let Some(s) = v.source_label() {
        println!("  radar: {s} (ASTERIX)");
    }
    let mut tracks: Vec<_> = v.tracks.iter().collect();
    tracks.sort_by(|a, b| a.last.range().total_cmp(&b.last.range()));
    for t in tracks {
        let r = &t.last;
        // Mode S, when the feed gives it: the callsign and the address.
        let mode_s = match (&r.callsign, r.address) {
            (Some(c), Some(a)) => format!(" · {c} ({a:06X})"),
            (None, Some(a)) => format!(" · Mode S {a:06X}"),
            (Some(c), None) => format!(" · {c}"),
            (None, None) => String::new(),
        };
        // What the aircraft says of itself (Mode S registers): where it is
        // going and its air data.
        let ms = &t.mode_s;
        let own: String = [
            ms.intent
                .and_then(|i| i.mcp_ft.filter(|&f| f > 0))
                .map(|f| format!("sel {}", decsat_modem::mode_s::altitude_text(f))),
            ms.intent
                .and_then(|i| i.qnh_hpa)
                .map(|q| format!("{q:.0} hPa")),
            ms.heading_speed
                .and_then(|h| h.ias_kt)
                .map(|v| format!("IAS {v}")),
            ms.heading_speed
                .and_then(|h| h.mach)
                .map(|m| format!("M{m:.3}")),
            ms.vertical_rate()
                .filter(|v| v.abs() >= 150)
                .map(|v| format!("{v:+} ft/min")),
        ]
        .into_iter()
        .flatten()
        .map(|s| format!(" · {s}"))
        .collect();
        // Where: from the radar; ADS-B's own place, and what it is.
        let (at, adsb) = match r.adsb {
            Some(a) => {
                use decsat_modem::asterix::{emergency_text, emitter_text};
                let what: String = [
                    a.emitter.map(|e| emitter_text(e).to_string()),
                    a.field_monitor.then(|| "field monitor".into()),
                    a.on_ground.then(|| "on the ground".into()),
                    a.emergency
                        .filter(|&e| e != 0)
                        .map(|e| format!("EMERGENCY: {}", emergency_text(e))),
                ]
                .into_iter()
                .flatten()
                .map(|s| format!(" · {s}"))
                .collect();
                (format!("{:8.4}, {:8.4}", a.lat, a.lon), what)
            }
            None => (
                format!("{:5.1} NM at {:5.1}°", r.range(), r.bearing()),
                String::new(),
            ),
        };
        println!(
            "  track {:03X}{mode_s} · squawk {} · {} · {} kt · {at} · heading {:3.0}° · {} reports{}{own}{adsb}",
            r.number,
            r.squawk.map_or("----".into(), |s| format!("{s:04}")),
            r.flight_level
                .map_or("no Mode C".into(), |f| format!("FL{f:03}")),
            r.ground_speed.map_or("-".into(), |g| g.to_string()),
            r.track(),
            t.reports,
            if r.updated() { "" } else { " (in decline)" }
        );
    }
}

/// A k × 128.5 kbit/s link's multiplex.
pub(crate) fn print_fast_tdm(s: &decsat_modem::tdmfast::FastStats) {
    // Where octets are: in the frame, or (when a timeslot spans frames) in
    // the superframe, frame after frame.
    let (sf, at) = match s.superframe {
        0 | 1 => (String::new(), "frame bits"),
        n => (
            format!(
                " · {n}-frame superframes{}",
                if s.phased { "" } else { " (placing)" }
            ),
            "superframe bits",
        ),
    };
    println!(
        "tdm 257 at {} × 128.5 kbit/s: {} · {} frames ({:.2} ms){sf} · {} alignment-bit errors · \
         {} losses · bits changed from 20 ms before {:.2} %",
        s.k,
        if s.aligned { "aligned" } else { "searching" },
        s.frames,
        1e3 * s.frame_seconds(),
        s.faw_errors,
        s.losses,
        100.0 * s.change
    );
    if !s.hdlc_runs.is_empty() {
        println!(
            "  HDLC timeslot: {:.0} kbit/s in octets at {at} {:?}, inverted line \
             · {} frames with a good FCS ({} fragments between flags or bad FCS)",
            s.hdlc_bps() / 1e3,
            s.hdlc_runs,
            s.hdlc_good,
            s.hdlc_bad
        );
    }
    for (i, m) in s.more_hdlc.iter().enumerate() {
        println!(
            "  HDLC timeslot {}: 64 kbit/s in octets at {at} {:?}, inverted line · {} frames \
             with a good FCS",
            i + 2,
            m.runs,
            m.good
        );
    }
    for c in &s.calls {
        println!(
            "  G.728 call on bits {}–{} of the 64 kbit/s timeslot at {at} {:?} · \
             {:.1} s of speech, {:.1} s of silence fill",
            c.bit,
            c.bit + 1,
            c.runs,
            c.talk_blocks as f64 * 0.04,
            c.fill_blocks as f64 * 0.04
        );
    }
}

/// The 257-bit TDM multiplex's report.
pub(crate) fn print_tdm(t: &decsat_modem::tdm257::TdmStats) {
    println!(
        "tdm 257: {} · {} frames (2 ms) · {} alignment-bit errors · {} losses · side data {}",
        if t.locked { "aligned" } else { "searching" },
        t.frames,
        t.faw_errors,
        t.losses,
        t.side_data
            .iter()
            .map(|b| char::from(b'0' + b))
            .collect::<String>()
    );
    for c in &t.calls {
        println!(
            "  call at {:.1} s for {:.1} s{} on channels {}",
            c.start as f64 * 0.002,
            c.seconds(),
            if c.open { " (still going)" } else { "" },
            c.channel_list()
        );
    }
    if let Some(v) = &t.voice {
        let ch: Vec<String> = (0..16)
            .filter(|c| v.channels >> c & 1 == 1)
            .map(|c| c.to_string())
            .collect();
        println!(
            "  G.728 call voice on channels {} · {:.1} s of speech decoded{}",
            ch.join(", "),
            v.talk_blocks as f64 * 0.04,
            if v.talking { " · speaking" } else { "" }
        );
    }
    for (c, ch) in t.channels.iter().enumerate() {
        println!(
            "  channel {c:2} (bit {c:2} of each word): {:12} changes 20 ms {:5.1} % · 4 ms {:5.1} % · ones {:4.1} %",
            ch.state.label(),
            100.0 * ch.change_20ms,
            100.0 * ch.change_4ms,
            100.0 * ch.ones
        );
    }
}

/// AMSAT's PSK beacon: the frames as text, and any housekeeping values.
fn print_hs(v: &decsat_engine::beacon::hs::HsView) {
    println!(
        "multimedia beacon: carrier {}, Es/N0 {:.1} dB, BER {} before FEC, {} frames good, {} missed, {} NB and {} WB waterfall lines{}",
        v.carrier_hz
            .map_or("not seen".to_string(), |f| format!("{f:+.1} Hz")),
        v.snr_db,
        v.ber.map_or("n/a".to_string(), |b| format!("{b:.1e}")),
        v.good,
        v.missed,
        v.nb_lines,
        v.wb_lines,
        if v.mirrored {
            ", spectrum mirrored"
        } else {
            ""
        },
    );
    for s in &v.spots {
        println!("  DX spot     {s}");
    }
    for s in &v.skimmer {
        println!("  CW skimmer  {s}");
    }
    if let Some(f) = &v.arriving {
        println!(
            "  file \"{}\": {} of {} frames so far",
            f.name, f.have, f.frames
        );
    }
    for f in &v.waiting {
        println!(
            "  file \"{}\": {} of {} frames, the rest when it is sent again",
            f.name, f.have, f.frames
        );
    }
    for f in &v.files {
        println!("  file \"{}\": {} bytes, complete", f.name, f.len);
        if let Some((inner, data)) = &f.inside {
            println!("    holds \"{inner}\", {} bytes", data.len());
        }
    }
}

fn print_barker(v: &decsat_modem::barker::BarkerView) {
    println!(
        "barker: {}, carrier {}, Es/N0 {:.1} dB, chip clock {:+.1} ppm, {} symbols, {} frames ({} slipped)",
        if v.locked { "locked" } else { "not locked" },
        v.carrier_hz
            .map_or("not seen".to_string(), |f| format!("{f:+.1} Hz")),
        v.esn0_db,
        v.chip_ppm,
        v.symbols,
        v.frames,
        v.slipped,
    );
    if let Some(n) = v.frame_symbols {
        println!(
            "  frame {n} symbols ({:.2} ms): {}",
            n as f64 / decsat_modem::barker::SYMBOL_RATE * 1e3,
            v.layout
        );
    }
    for f in &v.recent {
        println!(
            "  frame: {} symbols, {} preamble bits wrong, {} unique words ({} bits wrong){}",
            f.symbols,
            f.preamble_errors,
            f.unique_words,
            f.unique_word_errors,
            if f.slipped { ", carrier slipped" } else { "" }
        );
        for (k, (bits, bytes)) in f.blocks.iter().enumerate() {
            let hex: String = bytes.iter().take(24).map(|b| format!("{b:02X}")).collect();
            println!("    block {k}: {bits} bits  {hex}…");
        }
    }
}

fn print_p3(v: &decsat_engine::beacon::p3::P3View) {
    use decsat_modem::p3beacon::FRAME_BYTES;
    println!(
        "p3 beacon: carrier {}, line {:.0} dB, bits {:.1} dB, {} frames, {} good CRC, {} cut short, {} FEC blocks",
        v.carrier_hz
            .map_or("not seen".to_string(), |f| format!("{f:+.1} Hz")),
        v.line_db,
        v.quality_db,
        v.frames,
        v.good,
        v.partial,
        v.fec_good,
    );
    for f in &v.recent {
        let state = if f.fec {
            format!("FEC good, {} bytes corrected, first half", f.fec_corrected)
        } else if f.crc_ok {
            "CRC good".to_string()
        } else if f.complete {
            "CRC BAD".to_string()
        } else {
            format!("cut short, {}/{FRAME_BYTES} bytes", f.bytes.len())
        };
        println!(
            "  block {} ({state}, {} sync bits wrong)",
            f.block().unwrap_or('?'),
            f.sync_errors
        );
        if let Some(w) = decsat_modem::ao40::whole_orbit(&f.bytes) {
            let (lo, hi) = w
                .values
                .iter()
                .fold((f32::MAX, f32::MIN), |(lo, hi), &v| (lo.min(v), hi.max(v)));
            println!(
                "    whole-orbit data: #{:03X} {}, every {}/256 orbit, {} samples{}",
                w.address,
                w.name.unwrap_or("(raw)"),
                w.interval_ma,
                w.values.len(),
                if w.complete { ", complete" } else { "" },
            );
            if let (Some(a), Some(b)) = (&w.start, &w.last) {
                println!(
                    "    from {} {} (orbit ..{:02X}, MA {}) to {} {} (orbit ..{:02X}, MA {})",
                    a.date, a.time, a.orbit, a.ma, b.date, b.time, b.orbit, b.ma
                );
            }
            if !w.values.is_empty() {
                println!("    range {lo:.2} to {hi:.2} {}", w.unit);
                for row in w.values.chunks(16) {
                    let line: Vec<String> = row.iter().map(|v| format!("{v:.2}")).collect();
                    println!("    {}", line.join(" "));
                }
            }
        } else if f.is_text() {
            for line in f.lines() {
                println!("    {line}");
            }
        } else {
            for row in f.bytes.chunks(32) {
                let hex: String = row.iter().map(|b| format!("{b:02x}")).collect();
                println!("    {hex}");
            }
        }
    }
    if let Some((block, t)) = &v.telemetry {
        println!("  housekeeping (block {block}):");
        if let Some(u) = t.uptime_text() {
            println!("    uptime      {u}");
        }
        if let Some(c) = t.commands {
            println!("    commands    {c}");
        }
        if t.leila_requests.is_some() || t.leila_active.is_some() {
            println!(
                "    LEILA       {} requests, {} active",
                t.leila_requests.unwrap_or(0),
                t.leila_active.unwrap_or(0)
            );
        }
        if let Some(c) = t.temperature_c {
            println!("    temperature {c:.0} C");
        }
        if !t.voltages.is_empty() {
            println!("    voltages    {:?} V", t.voltages);
        }
        for (name, n) in &t.counters {
            println!("    {name:<11} {n}");
        }
    } else if let Some(h) = &v.ao40 {
        println!(
            "  AO-40 housekeeping ({} block, {} {} UTC, command {}):",
            h.block, h.date, h.time, h.command
        );
        for c in &h.channels {
            let value = if c.unit.is_empty() {
                format!("{} (raw)", c.raw)
            } else {
                format!("{:.2} {}", c.value, c.unit)
            };
            let dead = if c.dead {
                "  [sensor dead since 2000]"
            } else {
                ""
            };
            println!("    #{:03X} {:<28} {value}{dead}", c.address, c.name);
        }
    } else if !v.blocks.is_empty() {
        println!("  no housekeeping values in the blocks received");
    }
}

/// A beacon: its carrier, the telemetry's physical layer, the frames, and
/// the last few frames in hex.
pub(crate) fn print_beacon(v: &decsat_engine::beacon::BeaconView) {
    if let Some(c) = &v.carrier {
        println!(
            "beacon carrier: {}{}, offset {:+.1} Hz from the centre, C/N0 {:.1} dB-Hz, level {:.1} dB{}{}{}",
            if c.residual {
                "residual, "
            } else {
                "suppressed, "
            },
            if c.locked { "locked" } else { "not locked" },
            c.band_offset_hz,
            c.cn0_dbhz,
            c.level_db,
            c.drift_hz_min
                .map_or(String::new(), |d| format!(", drift {d:+.1} Hz/min")),
            c.index_rad
                .map_or(String::new(), |m| format!(", modulation index {m:.2} rad")),
            format_args!(", loop {:.0} Hz", c.loop_hz),
        );
    }
    match &v.telemetry {
        Some(t) => println!(
            "  telemetry: {} · {:.2} bit/s {}{} · {} bits{}",
            t.riding.describe(),
            t.bit_rate,
            t.coding.name(),
            t.eb_n0_db
                .map_or(String::new(), |e| format!(" · Eb/N0 ≈ {e:.1} dB")),
            t.bits,
            t.conv
                .as_ref()
                .map_or(String::new(), |c| format!(" · convolutional code {c}")),
        ),
        None if v.unmodulated => println!("  telemetry: none found (an unmodulated carrier)"),
        None => println!("  telemetry: not found yet"),
    }
    if let Some(t) = &v.telemetry
        && !t.other_subcarriers_hz.is_empty()
    {
        let others: Vec<String> = t
            .other_subcarriers_hz
            .iter()
            .map(|f| format!("{:.3} kHz", f / 1e3))
            .collect();
        println!(
            "  also: another subcarrier at {} (read it with --subcarrier)",
            others.join(", ")
        );
    }
    if let Some(f) = &v.framing {
        println!(
            "  frames: sync {} ({}{}), {} bits ({:.3} s), {}{} · {} frames, {} kept without their word, {} slips, {} losses, sync-word BER {:.1e}",
            f.word_hex,
            f.word_name,
            if f.blind { ", found blind" } else { "" },
            f.frame_bits,
            f.frame_seconds,
            f.reading.name(),
            if f.coded {
                ", after the Viterbi decoder"
            } else {
                ""
            },
            f.stats.frames,
            f.stats.flywheel,
            f.stats.slips,
            f.stats.losses,
            f.stats.sync_ber(f.word_len),
        );
    }
    if let Some((c, ok, bad)) = &v.checksum {
        let bytes = v.framing.as_ref().map_or(0, |f| f.frame_bits / 8);
        println!(
            "  check byte: {} · {ok} frames pass, {bad} fail",
            c.describe(bytes)
        );
    }
    if let Some(c) = &v.clock {
        println!(
            "  clock: bytes {}–{}, {} counts a second, now {} ({:.2} years)",
            c.byte,
            c.byte + c.len - 1,
            c.per_second,
            c.value,
            c.seconds() / (365.25 * 86400.0)
        );
        // Live only: matched against this computer's clock.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64());
        if let Some(t) = c.time_of_day(now) {
            println!(
                "  clock: {} UTC, counting from {} ({:+.1} s against this computer)",
                t.text(),
                t.epoch,
                t.ahead_s
            );
        }
    }
    // Rust note: `chain` runs one iterator after the other, and an `Option`
    // is one of no items or one.
    let words = v.nav.iter().flat_map(|n| n.lines());
    for (label, text) in words.chain(v.aocs.iter().flat_map(|a| a.lines())) {
        println!("  {}: {text}", label.to_lowercase());
    }
    if let Some(c) = &v.counter {
        println!(
            "  minor-frame counter: byte {} (mask {:02X}h), {}{}",
            c.byte,
            c.mask,
            match c.modulus {
                Some(m) => format!("{} minor frames a major frame", m),
                None => "wrap not seen yet".into(),
            },
            if c.down { ", counting down" } else { "" }
        );
    }
    if let Some(c) = &v.ccsds {
        let s = &c.stats;
        println!(
            "  ccsds: {} · {} codeblocks, {} decoded, {} failed, {} symbols corrected, CRC {} ok / {} bad, {} frames missing",
            c.format.as_deref().unwrap_or("layout not found"),
            s.blocks,
            s.decoded,
            s.failed,
            s.corrected,
            s.crc_ok,
            s.crc_bad,
            s.lost
        );
        for ((scid, vcid), vc) in &s.channels {
            println!(
                "    spacecraft {scid} ({scid:03X}h) VC {vcid}: {} frames ({} idle), last count {}",
                vc.frames, vc.idle, vc.last_count
            );
        }
        // The registry's names for the identifier (any band: the CLI does
        // not know the LNB) and the command receiver's report.
        if let Some(h) = &s.last {
            match decsat_modem::scid::describe(h.version, h.scid, None) {
                Some(names) => println!("    CCSDS registry: {names}"),
                None => println!("    CCSDS registry: {} is not listed", h.scid),
            }
        }
        if let Some(w) = s.ocf {
            match s.clcw() {
                Some(k) => println!(
                    "    command link ({w:08X}h): {} · command VC {} · next frame {} · changed {} time(s)",
                    k.text(),
                    k.vcid,
                    k.report,
                    s.ocf_changes
                ),
                None => println!("    control field {w:08X}h (not a link control word)"),
            }
        }
    }
    let log = v.log.lock().unwrap_or_else(|e| e.into_inner());
    let good: Vec<_> = log.frames.iter().filter(|f| f.good).collect();
    if !good.is_empty() {
        println!("  last frames (index: first 48 bytes):");
        for f in good.iter().rev().take(6).rev() {
            let hex: String = f
                .bytes
                .iter()
                .take(48)
                .map(|b| format!("{b:02x}"))
                .collect();
            println!(
                "    {:9.3} s  {:>4}: {hex}",
                f.t_s,
                f.index.map_or("-".to_string(), |i| i.to_string())
            );
        }
    }
}

/// A TDMA VFO's carriers: their bursts, layout, slot grid and terminals.
/// The Intelsat 19 outbound: its frames, what its packets were, and the
/// call signalling in time order.
pub(crate) fn print_is19(v: &decsat_modem::is19::OutboundView) {
    use decsat_modem::is19::PacketKind;
    let s = &v.stats;
    let f = &s.framer;
    println!(
        "is19 outbound: {} frames ({:.1} s), {} sync words missed, {} acquisitions, {} sub-frames read across carrier slips, {} dropped, load {:.0} %",
        f.frames,
        s.seconds,
        f.uw_misses,
        f.acquisitions,
        f.slips_repaired,
        f.bad_subframes,
        100.0 * s.load()
    );
    let kinds: Vec<String> = PacketKind::ALL
        .iter()
        .filter(|&&k| s.count(k) > 0)
        .map(|&k| format!("{} {}", k.name(), s.count(k)))
        .collect();
    println!("  packets: {}", kinds.join(" · "));
    if s.seconds > 0.0 {
        println!(
            "  traffic {:.1} kbit/s",
            s.traffic_bits as f64 / s.seconds / 1e3
        );
    }
    if !v.events.is_empty() {
        println!("  call signalling (time from the start, s):");
        for e in &v.events {
            println!("    {:8.3}  {}", e.t_s, e.describe());
        }
    }
    if !v.calls.is_empty() {
        println!("  calls (calling terminal (its channel) ↔ called terminal (its channel)):");
        for c in &v.calls {
            println!("    {:8.3}  {}", c.t_s, c.describe());
        }
    }
}

pub(crate) fn print_tdma(v: &decsat_engine::TdmaView) {
    for (i, c) in v.channels.iter().enumerate() {
        println!(
            "tdma #{i}: {:+.1} kHz, {:.1} kS/s α {:.2}, {} · {} bursts ({:.0}/s, on {:.0} %) · {} · MER {:.1} dB, {:.1} dB over the floor",
            c.center_hz / 1e3,
            c.symbol_rate / 1e3,
            c.alpha,
            c.modulation.map_or("modulation ?", |m| m.name()),
            c.bursts,
            c.per_s,
            100.0 * c.duty,
            c.len_symbols
                .map_or("length ?".to_string(), |l| format!("{l} symbols")),
            c.mer_db,
            c.snr_db
        );
        match &c.layout {
            Some(l) => println!("  layout: {} (from {} bursts)", l.describe(), l.bursts),
            None => println!("  layout: not read yet"),
        }
        println!("  code: {}", tdma_code_text(&c.code, c.layout.is_some()));
        if !c.header.is_empty() {
            println!("  header fields (symbols: latest ← before · values · changes):");
            for f in &c.header {
                let at = if f.from == f.to {
                    format!("{}", f.from)
                } else {
                    format!("{}–{}", f.from, f.to)
                };
                println!(
                    "    {at:>9}: {} · {} values ({:.0} % one) · changes in {:.0} % of bursts",
                    f.history.join(" ← "),
                    f.distinct,
                    100.0 * f.commonest_share,
                    100.0 * f.change_share
                );
            }
        }
        if let Some(g) = &c.grid {
            let ms = |sym: f64| sym / c.symbol_rate * 1e3;
            println!(
                "  slots: {:.2} symbols ({:.4} ms), guard {:.1} symbols, ranged within ±{:.2} symbols, {:.0} % used",
                g.period,
                ms(g.period),
                g.guard,
                g.spread,
                100.0 * g.occupancy,
            );
            if let Some(f) = &g.frame {
                println!(
                    "  frame: {:.3} ms = {:.2} slots + a {:.0}-symbol ({:.3} ms) silence",
                    ms(f.period),
                    f.slots(g.period),
                    f.silence,
                    ms(f.silence)
                );
            }
        }
        if !c.terminals.is_empty() {
            println!("  terminals ({}):", c.terminals.len());
            for t in c.terminals.iter().take(12) {
                println!(
                    "    {:>8} {:6} bursts ({:3.0} % idle)  {:+6.1} dB  {:+8.0} Hz  {:+.2} symbols into the slot",
                    t.id.as_deref().unwrap_or("-"),
                    t.bursts,
                    100.0 * t.idle as f64 / t.bursts.max(1) as f64,
                    t.power_db,
                    t.freq_hz,
                    t.offset
                );
            }
        }
    }
}

/// Programme audio: the IBS scrambling it came out of and the apt-X in it.
fn print_programme(p: &decsat_engine::ProgrammeView) {
    if let Some(i) = &p.ibs {
        println!(
            "ibs: synchronous scrambler (x^15+x^14+1, 128-frame multiframe) · {} frames · \
             found {}× · lost {}× · TS16 {}",
            i.frames,
            i.found,
            i.losses,
            i.ts16.map_or("varies".into(), |v| format!("{v:02X}h"))
        );
    }
    let a = &p.aptx;
    if let Some(m) = &p.mpeg {
        println!(
            "programme: {} · {} frames · {} losses{}",
            p.codec,
            m.frames,
            m.losses,
            match m.header {
                Some(h) if h.crc => " · CRC".to_string(),
                _ => String::new(),
            }
        );
    } else if p.g726.locked {
        println!(
            "programme: {} · {} Hz · first nibble {} · second nibble {} · {} samples",
            p.codec,
            p.rate,
            if p.g726.active[0] { "active" } else { "idle" },
            if p.g726.active[1] { "active" } else { "idle" },
            p.g726.samples
        );
    } else if a.locked {
        println!(
            "programme: {} · {} · {} Hz · codewords from bit {} · LL lag-1 {:.2}{} · \
             {} codewords · {:.1} % clipped",
            p.codec,
            if a.stereo { "stereo" } else { "mono" },
            p.rate,
            a.offset,
            a.lag1,
            if a.stereo {
                format!(" · L/R {:.2}", a.lr)
            } else {
                String::new()
            },
            a.codewords,
            100.0 * a.clipped
        );
    } else {
        println!(
            "programme: {} not found yet ({} searches)",
            p.codec, a.searches
        );
    }
    if !p.levels_db.is_empty() {
        let l: Vec<String> = p.levels_db.iter().map(|d| format!("{d:.1}")).collect();
        println!("  levels {} dBFS", l.join(" / "));
    }
    if let Some((path, n)) = &p.record_file {
        println!("  recorded to {} ({n} bytes)", path.display());
    }
    if let Some(at) = a.autosync {
        println!(
            "  AutoSync word {at} codewords into each 128, in the {} channel (played as the left)",
            if a.swapped { "second" } else { "first" }
        );
    }
    if let Some(e) = &p.error {
        println!("  error: {e}");
    }
}

/// An Inmarsat GMR-2+ carrier's beam, frame number and System Information.
/// An Inmarsat-C carrier's frames and log.
fn print_stdc(v: &decsat_engine::stdc::StdcView) {
    println!(
        "Inmarsat-C: {} frames ({} missed), carrier {:+.1} Hz, Es/N0 {:.1} dB · last frame {} ({} UTC), channel BER {:.2} % · {} phase jumps in all · carrier found {} time(s)",
        v.frames,
        v.missed,
        v.carrier_hz,
        v.es_n0_db,
        v.frame_number.map_or("-".into(), |n| n.to_string()),
        v.time_utc.as_deref().unwrap_or("-"),
        100.0 * v.channel_ber,
        v.flips_total,
        v.acquisitions
    );
    if v.too_narrow || v.frames == 0 {
        println!("  {}", v.message);
    }
    if let Some(st) = &v.station {
        println!("  {st} · {}", v.region.as_deref().unwrap_or("?"));
    }
    if v.frames > 0 {
        let kinds: Vec<String> = v.kinds.iter().map(|(k, n)| format!("{k} {n}")).collect();
        println!(
            "  packets: {} good, {} without checksum, {} bad{}{} · {}",
            v.packets_good,
            v.packets_unsent,
            v.packets_bad,
            if v.bad_ends > 0 {
                format!(" · {} frame(s) ended at an unreadable header", v.bad_ends)
            } else {
                String::new()
            },
            if v.multiframe_lost > 0 {
                format!(" · {} multiframe packet(s) lost", v.multiframe_lost)
            } else {
                String::new()
            },
            kinds.join(", ")
        );
    }
    if v.messages > 0 || !v.open.is_empty() {
        println!(
            "  messages: {} ({} whole, {} EGC, {} EGC repeats dropped), {} still open",
            v.messages,
            v.messages_whole,
            v.egc_messages,
            v.egc_repeats,
            v.open.len()
        );
    }
    for m in &v.open {
        println!("  open at the end: {}", m.line);
    }
    if let Some(p) = &v.records {
        println!("  packets and messages recorded to {}", p.display());
    }
    for l in &v.lines {
        println!("  [{:7.2} s] {}", l.seconds, l.text);
    }
}

fn print_gmr2(v: &decsat_engine::gmr2::Gmr2View) {
    println!(
        "GMR-2+: {} runs, carrier {:+.0} Hz, Eb/N0 {:.1} dB · sync {} good {} bad · BCCH {} good {} bad · m-sequence {} · HM sync {}",
        v.runs,
        v.carrier_hz,
        v.eb_n0_db,
        v.sch_good,
        v.sch_bad,
        v.bcch_good,
        v.bcch_bad,
        v.mseq_runs,
        v.hms_runs
    );
    if let Some(s) = &v.sch {
        println!(
            "  beam NCC {} BCCC {} · FN {} (T1 {} T2 {} T3' {})",
            s.ncc,
            s.bccc,
            v.frame_number.unwrap_or(0),
            s.t1,
            s.t2,
            s.t3p
        );
    }
    println!(
        "  seen: {} · beam map {}/22",
        v.seen.join(" "),
        v.beam_map_segments
    );
    for l in &v.lines {
        println!("  [{:7.2} s] {:5} {}", l.seconds, l.title, l.text);
    }
    if !v.blocks.is_empty() {
        println!("  raw broadcast blocks ({} distinct, 23 octets each):", v.blocks.len());
        for b in v.blocks.iter() {
            let hex: String = b
                .octets
                .iter()
                .map(|x| format!("{x:02x}"))
                .collect::<Vec<_>>()
                .join(" ");
            println!("    [{:7.2} s] {:6} {hex}", b.seconds, b.name);
        }
    }
    if !v.hms.is_empty() {
        println!("  HM-sync symbols ({}):", v.hms.len());
        for h in v.hms.iter() {
            println!(
                "    [{:7.2} s] A={:2} B={:2} (q {:.2})",
                h.seconds, h.a, h.b, h.quality
            );
        }
    }
    if !v.raw_runs.is_empty() {
        println!(
            "  raw undecoded frames 15-25 ({} distinct, hard bits):",
            v.raw_runs.len()
        );
        for r in v.raw_runs.iter() {
            let hex: String = r.bits.iter().map(|x| format!("{x:02x}")).collect();
            println!("    [{:7.2} s] {:5} {:4}b {hex}", r.seconds, r.kind, r.nbits);
        }
    }
}
