// made by CasualArclamp
//! DecSAT command line.
//!
//! M0 provides `modcods` (print the coding tables) and `analyse` (read an IQ
//! file and report level/spectrum occupancy). `decode` and `modulate` arrive
//! with the later milestones.

mod biss;
mod cidgen;
mod decode;
mod mcast;
mod payload;
mod pcap;
mod record;
mod remote;
mod scene;
mod sdrpp;
mod tx;

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use decsat_core::{FecFrame, RxConfig, SampleFormat, s2_modcod_table, s2x_modcod_table};
use decsat_engine::{Receiver, estimate_band};
use decsat_io::{IqFileReader, IqSource, format_from_path};

#[derive(Parser)]
#[command(
    name = "decsat",
    version,
    about = "DVB-S2/S2X receiver with GSE/IP de-encapsulation"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

// Parsed once at start-up, so the size of its biggest variant (Decode's
// many options) costs nothing worth boxing for.
#[allow(clippy::large_enum_variant)]
#[derive(Subcommand)]
enum Command {
    /// Print the modulation and coding table.
    Modcods,
    /// Run a decoder on a decsat-server: the display and TS come here.
    Remote(remote::RemoteArgs),
    /// Read an IQ file and report basic signal statistics.
    Analyse {
        /// IQ capture to read.
        file: PathBuf,
        /// Sample format; inferred from the extension (or a WAV header)
        /// when omitted.
        #[arg(long, value_parser = parse_format)]
        format: Option<SampleFormat>,
        /// Sample rate in samples/s (e.g. 2e6 or 2000000); a WAV header's
        /// wins.
        #[arg(long, default_value_t = 2_000_000.0)]
        rate: f64,
        /// Stop after this many blocks (0 = whole file).
        #[arg(long, default_value_t = 8)]
        blocks: usize,
    },
    /// Write a synthetic RRC-shaped QPSK capture, for testing the chain.
    ///
    /// This is a signal generator, not yet a DVB-S2 modulator: it has no
    /// PLFRAMEs or FEC. It exists so the display and acquisition stages have
    /// something with the right spectral shape to chew on. The real modulator
    /// arrives in M6.
    Synth {
        /// Output file (`.cs8`, `.cs16` or `.cf32` picks the format).
        out: PathBuf,
        /// Sample rate in samples/s.
        #[arg(long, default_value_t = 2_000_000.0)]
        rate: f64,
        /// Symbol rate in symbols/s.
        #[arg(long, default_value_t = 500_000.0)]
        symbol_rate: f64,
        /// Roll-off factor.
        #[arg(long, default_value_t = 0.20)]
        alpha: f64,
        /// Carrier frequency offset in Hz.
        #[arg(long, default_value_t = 0.0)]
        offset: f64,
        /// Es/N0 in dB (very large = no noise).
        #[arg(long, default_value_t = 12.0)]
        esn0: f64,
        /// Duration in seconds.
        #[arg(long, default_value_t = 1.0)]
        seconds: f64,
        /// PRNG seed, so a capture is reproducible.
        #[arg(long, default_value_t = 1)]
        seed: u64,
    },
    /// Write a multi-carrier 8 MS/s test capture: two DVB-S2 carriers (one
    /// ACM), plain QPSK and a CW tone.
    Scene {
        /// Output file; `.cs8` is what a HackRF records.
        #[arg(default_value = "decsat-scene_8Msps.cs8")]
        out: PathBuf,
        #[arg(long, default_value_t = 4.0)]
        seconds: f64,
    },
    /// Write a test capture of a DVB-S2 carrier with a DVB-CID (carrier ID,
    /// ETSI TS 103 129) under it: identifier, position, telephone and text.
    Cid(cidgen::CidArgs),
    /// Modulate an MPEG-TS (a file, a UDP stream, or the test stream) onto a
    /// DVB-S2/S2X carrier, to an IQ file.
    Tx(tx::TxArgs),
    /// Write every test signal (the scene and the CID capture) into a
    /// folder.
    TestSignals {
        #[arg(default_value = "tests")]
        dir: PathBuf,
    },
    /// Run a modem data recording (.bin) through the payload stage again:
    /// format, Paradise framing, the TDM multiplex inside.
    Payload(payload::PayloadArgs),
    /// Read a PCAP of IP again (a VFO's, written on Record): a radar
    /// station's monitoring traffic in it, unit by unit.
    Pcap(pcap::PcapArgs),
    /// List the multicast radio in a recorded transport stream (IP from MPE):
    /// what each stream is, now-playing messages; decode or record them.
    Mcast(mcast::McastArgs),
    /// Descramble a recorded transport stream with its BISS key (or
    /// scramble a clear one, with --scramble).
    Biss(biss::BissArgs),
    /// Capture raw IQ from the HackRF to .cs8 files — one frequency or a
    /// sweep — named so `scan` and `decode` read them straight back.
    Record(record::RecordArgs),
    /// Survey a capture: find every carrier and identify each one blind.
    Scan {
        file: PathBuf,
        #[arg(long, value_parser = parse_format)]
        format: Option<SampleFormat>,
        /// Sample rate; taken from the file name (…_8Msps…) when omitted.
        #[arg(long)]
        rate: Option<f64>,
        /// Give up waiting for results after this many seconds.
        #[arg(long, default_value_t = 30.0)]
        timeout: f64,
        /// Then decode: run each identified carrier's decoder (TPC 2964,
        /// FastLink, DVB-S2, DVB-S, Viterbi, IS-19, beacon, TDMA, BGAN,
        /// Inmarsat-C, Aero) over the whole capture and report what each one
        /// found.
        #[arg(long)]
        decode: bool,
        /// With --decode: run only these decoders (comma-separated or
        /// repeated, named as for `decode --decoder`: bgan, stdc, aero, ip, dvbs, tpc,
        /// fastlink, viterbi, is19, beacon, tdma …). Every carrier is still
        /// listed and identified.
        #[arg(long, value_delimiter = ',', requires = "decode")]
        only: Vec<String>,
        /// With --decode: write the decoders' outputs (PCAP, payload, data)
        /// here, each carrier's files named by its number and offset.
        /// Without it the decoded data is reported, not kept.
        #[arg(long, requires = "decode")]
        out: Option<PathBuf>,
    },
    /// Run one decoder over a capture — or live from a radio — and report
    /// what it finds.
    Decode {
        /// The capture (not needed with --hackrf, --fobos, --airspy, --sdrplay or --pluto).
        file: Option<PathBuf>,
        /// Live from the HackRF instead: its centre frequency, MHz (as it
        /// tunes: L-band behind an LNB). Receive only, antenna power off.
        #[arg(long)]
        hackrf: Option<f64>,
        /// Live from another program over the network instead: raw IQ from
        /// `tcp://HOST:PORT` (SDR++'s IQ Exporter as a TCP server),
        /// `listen://ADDR:PORT` or `udp://ADDR:PORT`; an rtl_tcp server is
        /// recognised. Needs --rate.
        #[arg(long)]
        net: Option<String>,
        #[command(flatten)]
        remote: remote::RemoteIqArgs,
        #[command(flatten)]
        sdrpp: sdrpp::SdrppArgs,
        /// The network stream's sample type: int8, uint8, int16, int32 or
        /// float32.
        #[arg(long, default_value = "int8")]
        iq: String,
        /// HackRF IF (LNA) gain, dB: 0–40 in 8 dB steps.
        #[arg(long, default_value_t = 24)]
        lna: u16,
        /// HackRF baseband (VGA) gain, dB: 0–62 in 2 dB steps.
        #[arg(long, default_value_t = 20)]
        vga: u16,
        /// HackRF RF amplifier on (+14 dB).
        #[arg(long)]
        amp: bool,
        /// Live from a Fobos SDR instead: its centre frequency, MHz (RF input,
        /// 50–6000 MHz). Needs RigExpert's fobos_sdr.dll (agile firmware) or
        /// fobos.dll (stock) beside decsat, or DECSAT_FOBOS_LIB. Receive only.
        #[arg(long, conflicts_with = "hackrf")]
        fobos: Option<f64>,
        /// Fobos RF LNA step, 0–3 (2 ≈ +16 dB, 3 ≈ +33 dB).
        #[arg(long, default_value_t = 1)]
        fobos_lna: u8,
        /// Fobos IF VGA gain, dB: 0–62 in 2 dB steps.
        #[arg(long, default_value_t = 16)]
        fobos_vga: u16,
        /// Live from an Airspy Mini / R2 or a HydraSDR RFOne instead: its
        /// centre frequency, MHz (24–1750). Pure Rust over USB; the bias tee
        /// only with --bias-tee.
        #[arg(long, alias = "hydrasdr", conflicts_with_all = ["hackrf", "fobos"])]
        airspy: Option<f64>,
        /// Airspy gain step, 0–21 (libairspy's linearity table; add
        /// --airspy-sensitivity for its sensitivity table).
        #[arg(long, default_value_t = 10)]
        airspy_gain: u8,
        /// Use the Airspy's sensitivity gain table.
        #[arg(long)]
        airspy_sensitivity: bool,
        /// Live from an SDRplay RSP (an RSPduo is used in single-tuner mode)
        /// instead: its centre frequency, MHz (0.001–2000). Needs the SDRplay
        /// API (sdrplay_api.dll, from sdrplay.com) installed, or beside decsat,
        /// or DECSAT_SDRPLAY_LIB. Receive only; the bias tee only with --bias-tee.
        #[arg(long, conflicts_with_all = ["hackrf", "fobos", "airspy", "net"])]
        sdrplay: Option<f64>,
        /// SDRplay LNA state, 0 = most gain (RSPduo: 0–9, 0–8 above 1 GHz).
        #[arg(long, default_value_t = 4)]
        sdrplay_lna: u8,
        /// SDRplay IF gain reduction, dB: 20 (most gain) to 59.
        #[arg(long, default_value_t = 40)]
        sdrplay_gr: u8,
        /// Use the RSPduo's Tuner B (Tuner 2) instead of Tuner A.
        #[arg(long)]
        sdrplay_tuner_b: bool,
        /// Power the antenna port through the radio's bias tee (HackRF 3.3 V,
        /// Airspy 4.5 V, SDRplay 4.7 V — an RSPduo on Tuner B only), for an
        /// LNA or active antenna. Not an LNB (13/18 V). Off when decsat exits.
        #[arg(long)]
        bias_tee: bool,
        /// Live from an ADALM-PLUTO, Pluto+ or LibreSDR instead: its centre
        /// frequency, MHz (70–6000; an AD9363 Pluto that was not unlocked
        /// takes 325–3800). Pure Rust over USB or the network. Receive only:
        /// the transmitter stays off.
        #[arg(long, alias = "plutoplus", conflicts_with_all = ["hackrf", "fobos", "airspy", "sdrplay", "net"])]
        pluto: Option<f64>,
        /// How to reach the Pluto: auto (USB if one is plugged in, else
        /// 192.168.2.1), usb (needs ADI's Pluto USB driver, WinUSB, on
        /// Windows) or ip:ADDRESS (a Pluto+ on Ethernet, or the Pluto's USB
        /// Ethernet).
        #[arg(long, default_value = "auto")]
        pluto_uri: String,
        /// Pluto receive gain: dB (about 0–71), or `agc` for its slow-attack
        /// AGC.
        #[arg(long, default_value = "40")]
        pluto_gain: String,
        /// Always 16-bit IQ, even when the firmware (Tezuka) offers 8-bit.
        #[arg(long)]
        pluto_16bit: bool,
        /// Divide a live radio's sample rate by 2, 4, 8, 16, 32 or 64 (a
        /// half-band filter cascade) before anything else: for a carrier
        /// much narrower than the radio's lowest rate. Any live source.
        #[arg(long, default_value_t = 1, value_parser = decimation)]
        decimate: u32,
        /// While a PCAP records (--out with an IP decoder), start a new
        /// file every this many minutes; each closed part is whole, for
        /// tools that read finished captures (BruteShark, NetworkMiner).
        #[arg(long)]
        pcap_rotate: Option<u64>,
        /// Stop after this many seconds (live runs otherwise go on until
        /// stopped).
        #[arg(long)]
        seconds: Option<f64>,
        /// fastlink: record the data while a TDM channel is active, with
        /// the 10 s before (needs --out).
        #[arg(long)]
        record_on_activity: bool,
        #[arg(long, value_parser = parse_format)]
        format: Option<SampleFormat>,
        /// Sample rate; taken from the file name (…_320000Sps…) when omitted.
        /// Live radios default to HackRF 2, Airspy 6, Fobos 8, SDRplay 8, Pluto 4 MS/s.
        #[arg(long)]
        rate: Option<f64>,
        /// Decoder: id, ip, ns4, ts, dvbs, tpc, cdm600, cdm570, trunk, auto, fastlink, viterbi, cid, psk, tdma, pool, is19, bgan, aero, gmr2, stdc (Inmarsat-C), beacon, p3 (QO-100's PSK beacon).
        #[arg(long, default_value = "id")]
        decoder: String,
        /// VFO centre relative to the capture's centre, Hz.
        #[arg(long, default_value_t = 0.0, allow_hyphen_values = true)]
        offset: f64,
        /// VFO width, Hz (default 90 % of the sample rate).
        #[arg(long)]
        bandwidth: Option<f64>,
        /// Symbol rate, if known (found blind otherwise).
        #[arg(long)]
        symbol_rate: Option<f64>,
        /// Modulation for tpc/psk (bpsk, qpsk, 8psk, 16qam…).
        #[arg(long)]
        modulation: Option<String>,
        /// Coded modems (tpc, fastlink, viterbi): the data's descrambler
        /// instead of the search. auto, none, v35, v35-guard, mult:TAPS,
        /// add:TAPS:INIT[:OPTION…] (e.g. add:12,9,3,2:0x475:reset=2223;
        /// options fib|galois, out=fb|out=last, init=msb|init=lsb,
        /// reset=frame|never|N, skip=N, inv|noinv; left out: tried every
        /// way). See docs/manual/descramblers.md.
        #[arg(long)]
        descrambler: Option<String>,
        /// tpc: the modem's unique word in place of the codes' own: hex
        /// (F50B8, 0xF50B8) or bits (0b1111…), 8 to 32 bits, MSB first;
        /// looked for under every phase rotation. Left out: the codes' own,
        /// and an unknown UW looked for blind when those are not found.
        #[arg(long)]
        uw: Option<String>,
        /// Write the decoder's outputs (PCAP, TS, data, E1 audio) here.
        #[arg(long)]
        out: Option<PathBuf>,
        /// As fast as possible rather than in real time (nothing is
        /// dropped: the file waits for slow decoders).
        #[arg(long)]
        fast: bool,
        /// Record this E1 timeslot (or D&I++ channel, or packet channel:
        /// its byte over 8, 18h as 3) to a .wav in --out.
        #[arg(long)]
        e1_record: Option<u8>,
        /// fastlink: record the TDM multiplex's call voice (G.728) to a
        /// .wav in --out.
        #[arg(long)]
        tdm_record: bool,
        /// Record a link's programme audio (apt-X in an IBS carrier) to a
        /// .wav in --out.
        #[arg(long)]
        programme_record: bool,
        /// psk: number the symbols in the .bin as the standard labels them,
        /// by position (`natural`), or Gray-coded by position (`gray`).
        #[arg(long, default_value = "standard")]
        labels: String,
        /// beacon: the data subcarrier's frequency from the carrier, Hz (found
        /// blind otherwise; a beacon with two subcarriers is read one at a
        /// time).
        #[arg(long)]
        subcarrier: Option<f64>,
        /// cid: low-SNR mode (searches 96–384 bits deep, looser threshold).
        #[arg(long)]
        low_snr: bool,
        /// cid: the receiver's clock correction, ppm (as the CID measures it).
        #[arg(long, default_value_t = 0.0, allow_hyphen_values = true)]
        clock_ppm: f64,
        /// psk: write the symbols' bits (packed, MSB first) rather than a
        /// byte a symbol.
        #[arg(long)]
        bits: bool,
        /// ip/ts: append every good BBFRAME to this file (each as: length,
        /// u16 little-endian; PLS MODCOD, one byte; the BBFRAME).
        #[arg(long)]
        bbframes: Option<PathBuf>,
        /// Open Wireshark and feed it the IP packets as they are decoded
        /// (bgan: the IPv4 carved from the payload; it captures from its standard input); closing it ends the run.
        #[arg(long)]
        wireshark: bool,
        /// pool: also run a VFO at OFFSET_HZ:BW_HZ on the hub's outbound,
        /// whose burst plan times the pool's bursts: they are then
        /// demodulated, and reported per terminal. MPEG-TS for a Newtec
        /// hub's D1h; `:ip` after it for a hub that signals in GSE (inroute
        /// plans every 125 ms).
        #[arg(long, value_name = "OFFSET_HZ:BW_HZ[:ip]", allow_hyphen_values = true)]
        plan_from: Option<String>,
    },
}

/// `--decimate`: one of the factors `decsat_io::Decimate` offers.
fn decimation(s: &str) -> std::result::Result<u32, String> {
    s.parse()
        .ok()
        .filter(|d| decsat_io::DECIMATIONS.contains(d))
        .ok_or_else(|| "1, 2, 4, 8, 16, 32 or 64".to_string())
}

fn parse_format(s: &str) -> std::result::Result<SampleFormat, String> {
    match s.to_ascii_lowercase().as_str() {
        "cs8" | "s8" | "i8" => Ok(SampleFormat::Cs8),
        "cu8" | "u8" => Ok(SampleFormat::Cu8),
        "cs16" | "s16" => Ok(SampleFormat::Cs16),
        "cs24" | "s24" => Ok(SampleFormat::Cs24),
        "cf32" | "fc32" | "f32" => Ok(SampleFormat::Cf32),
        other => Err(format!(
            "unknown format `{other}` (want cs8, cu8, cs16, cs24 or cf32)"
        )),
    }
}

/// A capture's sample format and rate: from its WAV header if it is a WAV
/// file (which then wins over the flags), else from the flags, the
/// extension and the file name.
pub(crate) fn capture_format_rate(
    file: &std::path::Path,
    format: Option<SampleFormat>,
    rate: Option<f64>,
) -> Result<(SampleFormat, f64)> {
    let info =
        decsat_io::probe_capture(file).with_context(|| format!("reading {}", file.display()))?;
    if info.wav {
        // `probe_capture` fills both from the header.
        return Ok((info.format.unwrap(), info.sample_rate.unwrap()));
    }
    let fmt = format
        .or(info.format)
        .context("cannot tell the sample format from the extension — pass --format")?;
    let rate = rate
        .or_else(|| rate_from_name(file))
        .context("cannot tell the sample rate from the file name — pass --rate")?;
    Ok((fmt, rate))
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Modcods => modcods(),
        Command::Analyse {
            file,
            format,
            rate,
            blocks,
        } => analyse(file, format, rate, blocks),
        Command::Synth {
            out,
            rate,
            symbol_rate,
            alpha,
            offset,
            esn0,
            seconds,
            seed,
        } => synth(SynthArgs {
            out,
            rate,
            symbol_rate,
            alpha,
            offset,
            esn0,
            seconds,
            seed,
        }),
        Command::Scene { out, seconds } => {
            scene::write(&out, seconds)?;
            println!(
                "wrote {} — {seconds:.1} s at {} MS/s, cs8",
                out.display(),
                scene::RATE / 1e6
            );
            Ok(())
        }
        Command::Tx(a) => tx::run(&a),
        Command::Cid(a) => {
            let cycle = cidgen::write(&a)?;
            println!("{}", cidgen::summary(&a, cycle));
            Ok(())
        }
        Command::TestSignals { dir } => {
            std::fs::create_dir_all(&dir)?;
            let out = dir.join("decsat-scene_8Msps.cs8");
            scene::write(&out, 4.0)?;
            println!(
                "wrote {} — 4.0 s at {} MS/s, cs8",
                out.display(),
                scene::RATE / 1e6
            );
            let a = cidgen::CidArgs::defaults(dir.join(cidgen::DEFAULT_NAME));
            let cycle = cidgen::write(&a)?;
            println!("{}", cidgen::summary(&a, cycle));
            Ok(())
        }
        Command::Mcast(a) => mcast::run(&a),
        Command::Payload(a) => payload::run(&a),
        Command::Pcap(a) => pcap::run(&a),
        Command::Record(a) => record::run(&a),
        Command::Biss(a) => biss::run(&a),
        Command::Scan {
            file,
            format,
            rate,
            timeout,
            decode,
            only,
            out,
        } => {
            // Checked before the scan starts, so a typo fails at once.
            let only = only
                .iter()
                .map(|n| decode::decoder_by_name(n.trim()))
                .collect::<Result<Vec<_>>>()?;
            scan(file, format, rate, timeout, decode, &only, out.as_deref())
        }
        Command::Remote(a) => remote::run(&a),
        Command::Decode {
            file,
            hackrf,
            net,
            remote,
            sdrpp,
            iq,
            lna,
            vga,
            amp,
            fobos,
            fobos_lna,
            fobos_vga,
            airspy,
            airspy_gain,
            airspy_sensitivity,
            sdrplay,
            sdrplay_lna,
            sdrplay_gr,
            sdrplay_tuner_b,
            bias_tee,
            pluto,
            pluto_uri,
            pluto_gain,
            pluto_16bit,
            decimate,
            pcap_rotate,
            seconds,
            record_on_activity,
            format,
            rate,
            decoder,
            offset,
            bandwidth,
            symbol_rate,
            modulation,
            descrambler,
            uw,
            out,
            fast,
            e1_record,
            tdm_record,
            programme_record,
            labels,
            subcarrier,
            low_snr,
            clock_ppm,
            bits,
            bbframes,
            wireshark,
            plan_from,
        } => {
            if let Some(m) = pcap_rotate {
                decsat_engine::fec::set_pcap_rotate_minutes(m);
            }
            decode::decode(decode::DecodeArgs {
                file,
                hackrf,
                net,
                remote,
                sdrpp,
                iq,
                lna,
                vga,
                amp,
                fobos,
                fobos_lna,
                fobos_vga,
                airspy,
                airspy_gain,
                airspy_sensitivity,
                sdrplay,
                sdrplay_lna,
                sdrplay_gr,
                sdrplay_tuner_b,
                bias_tee,
                pluto,
                pluto_uri,
                pluto_gain,
                pluto_16bit,
                decimate,
                seconds,
                record_on_activity,
                format,
                rate,
                decoder,
                offset,
                bandwidth,
                symbol_rate,
                modulation,
                descrambler,
                uw,
                out,
                fast,
                e1_record,
                tdm_record,
                programme_record,
                labels,
                subcarrier,
                low_snr,
                clock_ppm,
                bits,
                bbframes,
                wireshark,
                plan_from,
            })
        }
    }
}

/// Sample rate from a name like `…_8Msps…`, `…_500ksps…` or `…_2000000sps…`.
pub(crate) fn rate_from_name(path: &std::path::Path) -> Option<f64> {
    let stem = path.file_stem()?.to_str()?.to_ascii_lowercase();
    stem.split(['_', '-', ' ']).find_map(|t| {
        let n = t.strip_suffix("sps")?;
        let (num, mult) = match n.chars().last()? {
            'k' => (&n[..n.len() - 1], 1e3),
            'm' => (&n[..n.len() - 1], 1e6),
            _ => (n, 1.0),
        };
        num.parse::<f64>().ok().map(|v| v * mult)
    })
}

fn scan(
    file: PathBuf,
    format: Option<SampleFormat>,
    rate: Option<f64>,
    timeout: f64,
    decode: bool,
    only: &[decsat_engine::DecoderKind],
    out: Option<&std::path::Path>,
) -> Result<()> {
    use decsat_engine::{DecoderKind, Engine, EngineOptions, VfoSettings};
    use std::time::{Duration, Instant};

    let (fmt, rate) = capture_format_rate(&file, format, rate)?;
    let reader = IqFileReader::open(&file, fmt, rate, 1 << 16)
        .with_context(|| format!("opening {}", file.display()))?;
    println!("scanning {} at {:.3} MS/s", reader.describe(), rate / 1e6);
    // The capture's length in samples as the reader counts them (not the
    // file's size: a WAV header, a one-channel file).
    let file_samples = reader.samples();

    let mut eng = Engine::start(
        Box::new(reader),
        EngineOptions {
            realtime: false,
            loop_file: true,
            ..Default::default()
        },
    );

    // Let the averaged spectrum settle, then take the carrier list, and the
    // bursty bands once the burst meter has had its couple of seconds.
    let t0 = Instant::now();
    std::thread::sleep(Duration::from_millis(1500));
    while eng.front().burst_takes == 0 && t0.elapsed() < Duration::from_secs(6) {
        std::thread::sleep(Duration::from_millis(100));
    }
    let front = eng.front();
    if !front.burst_bands.is_empty() {
        // Where Bluetooth would leak in, were this a HackRF tuned here (a
        // raw file's tuning from its name: `decsat record` writes
        // `decsat-1733.8000MHz-…`).
        let tuned = Some(front.center_freq)
            .filter(|&f| f > 0.0)
            .or_else(|| tuning_in_name(&file));
        let bt = tuned.map_or_else(Vec::new, |f| {
            decsat_engine::bursty::bluetooth_offsets(f, rate / 2.0)
        });
        println!(
            "
bands that come and go (TDMA, or Bluetooth in a HackRF):"
        );
        for b in &front.burst_bands {
            println!(
                "  {:+9.1} .. {:+9.1} kHz  ({:6.1} kHz)  varies {:.1}× as much as the noise, {:4.1} dB up{}",
                b.lo_hz / 1e3,
                b.hi_hz / 1e3,
                b.width_hz() / 1e3,
                b.variation,
                b.level_db,
                if decsat_engine::bursty::is_bluetooth(b, &bt) {
                    format!(
                        "  — where Bluetooth leaks into a HackRF tuned to {:.1} MHz",
                        tuned.unwrap_or_default() / 1e6
                    )
                } else {
                    String::new()
                }
            );
        }
    }
    // The list a few times over: a weak carrier near the threshold (an
    // Inmarsat-C TDM at 7 dB) is in some lists and not others. And over
    // the whole capture: the file is read as fast as it goes, so a few
    // takes cover wherever the reading happened to be, and a carrier on
    // for part of it was listed by chance (LES 105, on for 160 s of a
    // 720 s capture: in 1 scan of 3).
    let t_list = Instant::now();
    let mut takes = vec![front.carriers];
    // Where in the capture each take was (samples read by then).
    let mut at = vec![front.samples];
    let mut read = front.samples;
    while takes.len() < CARRIER_TAKES
        || file_samples.is_some_and(|n| read < n) && t_list.elapsed() < CARRIER_LIST_MAX
    {
        std::thread::sleep(Duration::from_millis(500));
        let f = eng.front();
        read = f.samples;
        takes.push(f.carriers);
        at.push(f.samples);
    }
    if let Some(n) = file_samples.filter(|&n| read < n) {
        println!(
            "
carriers listed from the first {:.0} s of the {:.0} s capture (the rest was not read within {} s)",
            read as f64 / rate,
            n as f64 / rate,
            CARRIER_LIST_MAX.as_secs()
        );
    }
    let carriers = carriers_seen_twice(&takes);
    // A carrier in under three quarters of the takes of a whole capture may
    // be on for part of it: where it was seen, so that Identify can be made
    // to listen there (see `OnAir`).
    let on_air: Vec<Option<OnAir>> = carriers
        .iter()
        .map(|c| {
            let n = file_samples.filter(|&n| read >= n && n > 0)?;
            let seen: Vec<u64> = takes
                .iter()
                .zip(&at)
                .filter(|(t, _)| t.iter().any(|x| same_carrier(x, c)))
                .map(|(_, &p)| p % n)
                .collect();
            (seen.len() * 4 < takes.len() * 3).then(|| OnAir {
                seen,
                reach: read / takes.len() as u64,
                len: n,
            })
        })
        .collect();
    if carriers.is_empty() {
        println!("no carriers found");
        return Ok(());
    }
    println!("\n{} carriers:", carriers.len());

    let mut ids = Vec::new();
    let mut settings = Vec::new();
    for (i, c) in carriers.iter().enumerate() {
        println!(
            "  #{i}  {:+9.1} kHz  ~{:>8.1} kS/s  {:6.1} kHz wide  {:5.1} dB{}",
            c.center_hz / 1e3,
            c.symbol_rate_hz / 1e3,
            c.bandwidth_hz / 1e3,
            c.snr_db,
            if c.narrow { "  (narrow)" } else { "" }
        );
        let bw = if c.narrow {
            c.fit_among(20e3, &carriers)
        } else {
            c.vfo_bandwidth_among(&carriers)
        };
        let s = VfoSettings::new(format!("#{i}"), c.center_hz, bw, DecoderKind::Identify);
        ids.push(eng.add_vfo(s.clone()));
        settings.push(s);
    }

    println!("\nidentifying…");
    let mut found = vec![None; ids.len()];
    // Part-time carriers whose answer named nothing and came from where they
    // were off the air: heard again where they are on, below.
    let mut again = vec![false; ids.len()];
    // The latest provisional answer of each VFO not yet taken: reported
    // at the timeout rather than nothing.
    let mut latest: Vec<Option<decsat_engine::Identification>> = vec![None; ids.len()];
    // Wall time after which a provisional answer is taken: within the
    // timeout however short it is.
    let prov_wall = SCAN_PROVISIONAL_WALL.min(Duration::from_secs_f64(0.8 * timeout.max(0.0)));
    let t_id = Instant::now();
    while found.iter().zip(&again).any(|(f, &a)| f.is_none() && !a)
        && t_id.elapsed().as_secs_f64() < timeout
    {
        let pos = eng.front().samples;
        for (i, &id) in ids.iter().enumerate() {
            if again[i] {
                continue;
            }
            // A provisional answer (too short a listen) is taken only once
            // the VFO has heard a while of signal, as the GUI's survey
            // does: a slow carrier's first 2 s can miss what the longer
            // listen sees (a weak Inmarsat-C TDM's rate, a TDM's unique
            // word). Signal time, not wall time: with 17 VFOs on a 2.4 MS/s
            // capture, 8 s of wall time once gave each under 2 s of signal.
            // Wall time only as the last resort.
            let Some(st) = eng.vfo_status(id).filter(|_| found[i].is_none()) else {
                continue;
            };
            let take =
                !st.provisional || st.listened_s > SCAN_PROVISIONAL_S || t_id.elapsed() > prov_wall;
            if !take {
                if st.identification.is_some() {
                    latest[i] = st.identification;
                }
                continue;
            }
            if let Some(ident) = st.identification {
                if names_nothing(&ident) && on_air[i].as_ref().is_some_and(|o| !o.covers(pos)) {
                    eng.remove_vfo(id);
                    again[i] = true;
                    continue;
                }
                println!("  #{i}  {}", ident.summary());
                found[i] = Some(ident);
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    drop(eng);
    // The second listen: the capture opened again where the carrier was
    // seen, Identify on it alone (LES 105, on 185–345 s of a 720 s
    // capture, was "no signal" from its first seconds).
    for i in (0..ids.len()).filter(|&i| again[i]) {
        let Some(o) = &on_air[i] else { continue };
        let at = o.listen_at();
        let reader = IqFileReader::open(&file, fmt, rate, 1 << 16)?.skip_samples(at)?;
        let mut eng = Engine::start(
            Box::new(reader),
            EngineOptions {
                realtime: false,
                loop_file: true,
                ..Default::default()
            },
        );
        let id = eng.add_vfo(settings[i].clone());
        let t = Instant::now();
        while t.elapsed() < SCAN_AGAIN_WALL {
            if let Some(st) = eng.vfo_status(id)
                && (!st.provisional
                    || st.listened_s > SCAN_PROVISIONAL_S
                    || t.elapsed() > SCAN_PROVISIONAL_WALL)
                && let Some(ident) = st.identification
            {
                println!(
                    "  #{i}  {} (heard from {:.0} s in, where it was on the air)",
                    ident.summary(),
                    at as f64 / rate
                );
                found[i] = Some(ident);
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    for i in 0..found.len() {
        if found[i].is_none() {
            match latest[i].take() {
                Some(ident) if !again[i] => {
                    println!(
                        "  #{i}  {} (provisional: the longer listen did not end within {timeout:.0} s)",
                        ident.summary()
                    );
                    found[i] = Some(ident);
                }
                _ => println!("  #{i}  (no result within {timeout:.0} s)"),
            }
        }
    }
    if !decode {
        return Ok(());
    }

    // The decode pass: the capture once more from the start, not looped
    // (a decoder would take the loop's seam for a fault) and lossless (the
    // file waits for slow decoders), a VFO on each carrier Identify named.
    let reader = IqFileReader::open(&file, fmt, rate, 1 << 16)?;
    let mut eng = Engine::start(
        Box::new(reader),
        EngineOptions {
            realtime: false,
            loop_file: false,
            ..Default::default()
        },
    );
    let mut runs = Vec::new();
    let mut stdc_centres: Vec<f64> = Vec::new();
    for (i, (c, ident)) in carriers.iter().zip(&found).enumerate() {
        let Some(ident) = ident else { continue };
        let bw = if c.narrow {
            c.fit_among(20e3, &carriers)
        } else {
            c.vfo_bandwidth_among(&carriers)
        };
        // A beacon: wide enough for its telemetry's sidebands.
        let bw = match ident.beacon.filter(|b| b.telemetry.is_some()) {
            Some(b) => bw.max(2.3 * b.reach_hz),
            None => bw,
        };
        let centre = c.center_hz + ident.center_offset_hz;
        for kind in only_these(decoders_for(ident), only) {
            // One STD-C decoder a carrier: a second name for it is skipped.
            if kind == decsat_engine::DecoderKind::Stdc
                && stdc_centres
                    .iter()
                    .any(|&f: &f64| (f - centre).abs() < STDC_SAME_CARRIER_HZ)
            {
                println!("#{i}: the same Inmarsat-C carrier as one above — not decoded twice");
                continue;
            }
            if kind == decsat_engine::DecoderKind::Stdc {
                stdc_centres.push(centre);
            }
            // Centred on the carrier as Identify measured it.
            let s = scan_vfo(format!("#{i}"), centre, bw, kind, ident.symbol_rate, out);
            runs.push((i, kind, eng.add_vfo(s)));
        }
    }
    if runs.is_empty() {
        if only.is_empty() {
            println!("\nnothing to decode: no carrier has a decoder");
        } else {
            let names: Vec<&str> = only.iter().map(|k| k.key()).collect();
            println!(
                "\nnothing to decode: no carrier was identified for {}",
                names.join(", ")
            );
        }
        return Ok(());
    }
    println!("\ndecoding {} carriers over the whole capture…", runs.len());
    // Every carrier's decoder runs at once, on its own thread; each says
    // how it is doing every so often, as `decode` does for its one.
    let t1 = Instant::now();
    let mut last_line = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(200));
        let front = eng.front();
        if let decsat_engine::SourceState::Failed(e) = &front.state {
            bail!("source failed: {e}");
        }
        if matches!(front.state, decsat_engine::SourceState::Ended) {
            break;
        }
        if last_line.elapsed() >= SCAN_PROGRESS_EVERY {
            last_line = Instant::now();
            println!(
                "\n[{:5.1} s] {:.1} s of the capture read",
                t1.elapsed().as_secs_f64(),
                front.samples as f64 / rate
            );
            for &(i, kind, id) in &runs {
                if let Some(st) = eng.vfo_status(id) {
                    println!(
                        "{}",
                        scan_progress(
                            i,
                            carriers[i].center_hz,
                            kind,
                            &st.message,
                            st.load,
                            st.dropped
                        )
                    );
                }
            }
        }
    }
    // Every decoder through all it was given, before the reports.
    let settled = decode::wait_settled(&eng, decode::SETTLE_CAP);
    if !settled {
        println!(
            "(stopped waiting after {} s: the decoders are still {} blocks or frames behind)",
            decode::SETTLE_CAP.as_secs(),
            eng.pending_work()
        );
    }
    for (i, kind, id) in runs {
        let c = &carriers[i];
        println!(
            "\n#### #{i}  {:+.1} kHz  {} ({})",
            c.center_hz / 1e3,
            kind.label(),
            found[i]
                .as_ref()
                .and_then(|f| f.symbol_rate)
                .map_or("?".into(), |r| format!("{:.1} kS/s", r / 1e3))
        );
        match eng.vfo_status(id) {
            Some(st) => decode::report(&st),
            None => println!("no status from the VFO"),
        }
    }
    decode::close_or_discard(&eng, settled);
    Ok(())
}

/// The tuning a raw capture's name gives: an unsigned `…MHz` figure, as
/// `decsat record` names its files (a signed one is an offset, not a
/// tuning).
fn tuning_in_name(file: &std::path::Path) -> Option<f64> {
    let name = file.file_name()?.to_str()?;
    name.split(['-', '_'])
        .filter_map(|t| t.strip_suffix("MHz"))
        .filter(|t| !t.starts_with(['+', '-']))
        .find_map(|t| t.parse::<f64>().ok())
        .map(|mhz| mhz * 1e6)
}

/// The least width of a `scan --decode` STD-C VFO, Hz: the main lobe and
/// first sidelobes of its square pulses (as the live tests used).
const STDC_VFO_BW: f64 = 4000.0;

/// Two STD-C carriers named closer than this, Hz, are one (a sidelobe
/// listed apart finds its carrier's unique word too).
const STDC_SAME_CARRIER_HZ: f64 = 1500.0;

/// Carrier lists `scan` takes, half a second apart, at least; from a file,
/// until the whole capture has been read.
const CARRIER_TAKES: usize = 5;
/// The most time `scan` spends reading a capture for its carrier list.
const CARRIER_LIST_MAX: std::time::Duration = std::time::Duration::from_secs(60);

/// Where a part-time carrier was seen in a capture read whole: the read
/// positions (samples into the capture) of the takes it was in. Taken to be
/// on within `reach` (a take's spacing) of any of them.
struct OnAir {
    seen: Vec<u64>,
    reach: u64,
    len: u64,
}

impl OnAir {
    /// Where to listen again: the middle of where it was seen.
    fn listen_at(&self) -> u64 {
        let mut s = self.seen.clone();
        s.sort_unstable();
        s[s.len() / 2]
    }

    /// Whether the reading at `pos` samples (from the start, the capture
    /// looping) is where the carrier was seen.
    fn covers(&self, pos: u64) -> bool {
        let p = pos % self.len;
        self.seen.iter().any(|&s| {
            let d = p.abs_diff(s);
            d.min(self.len - d) <= self.reach
        })
    }
}

/// Identify's answer names no decoder (Viterbi, tried on any plain PSK
/// carrier, aside): "no signal", "modulated", a CW line.
fn names_nothing(ident: &decsat_engine::Identification) -> bool {
    decoders_for(ident)
        .iter()
        .all(|&k| k == decsat_engine::DecoderKind::Viterbi)
}

/// The same carrier in two lists: the centres within half the wider one's
/// width (or 500 Hz).
fn same_carrier(a: &decsat_engine::Carrier, b: &decsat_engine::Carrier) -> bool {
    (a.center_hz - b.center_hz).abs() <= (a.bandwidth_hz.max(b.bandwidth_hz) / 2.0).max(500.0)
}

/// The carriers in at least two of `takes` (and one in eight, when there
/// are many: a stray of noise is in one or two), each as in the take where
/// it stood highest, in frequency order. The same carrier in two takes: the
/// centres within half the wider one's width (or 500 Hz).
fn carriers_seen_twice(takes: &[Vec<decsat_engine::Carrier>]) -> Vec<decsat_engine::Carrier> {
    let same = same_carrier;
    let mut out: Vec<(decsat_engine::Carrier, usize)> = Vec::new();
    for take in takes {
        for c in take {
            match out.iter_mut().find(|(o, _)| same(o, c)) {
                Some((o, n)) => {
                    *n += 1;
                    if c.snr_db > o.snr_db {
                        *o = *c;
                    }
                }
                None => out.push((*c, 1)),
            }
        }
    }
    // Entries that drew together as the strongest takes replaced them are
    // one carrier: kept twice, each VFO would be narrowed to miss the other
    // and find "more than one carrier" (LES TDM at +20.2 kHz).
    let mut merged: Vec<(decsat_engine::Carrier, usize)> = Vec::new();
    for (c, n) in out {
        match merged.iter_mut().find(|(o, _)| same(o, &c)) {
            Some((o, m)) => {
                *m += n;
                if c.snr_db > o.snr_db {
                    *o = c;
                }
            }
            None => merged.push((c, n)),
        }
    }
    let mut kept: Vec<_> = merged
        .into_iter()
        .filter(|&(_, n)| n >= (takes.len() / 8).max(2).min(takes.len()))
        .map(|(c, _)| c)
        .collect();
    kept.sort_by(|a, b| a.center_hz.total_cmp(&b.center_hz));
    kept
}

/// How much signal a VFO hears, s, before `scan` takes a provisional
/// answer instead of waiting for Identify's longer listen (as the GUI).
const SCAN_PROVISIONAL_S: f64 = decsat_engine::PROVISIONAL_LISTEN_S;
/// The most a part-time carrier's second listen takes.
const SCAN_AGAIN_WALL: std::time::Duration = std::time::Duration::from_secs(30);
/// Wall time after which a scan takes a provisional answer anyway (before
/// its 30 s default timeout gives up).
const SCAN_PROVISIONAL_WALL: std::time::Duration = std::time::Duration::from_secs(20);

/// How often `scan --decode` reports each carrier's progress.
const SCAN_PROGRESS_EVERY: std::time::Duration = std::time::Duration::from_secs(5);

/// One carrier's progress line in `scan --decode`: its number, offset and
/// decoder, the decoder's own status line, and its thread's load (over
/// 100 % it is the one holding the file back).
fn scan_progress(
    i: usize,
    center_hz: f64,
    kind: decsat_engine::DecoderKind,
    message: &str,
    load: f32,
    dropped: u64,
) -> String {
    format!(
        "  #{i:<3} {:+9.1} kHz  {:<6} {message} · CPU {:.0} %{}",
        center_hz / 1e3,
        kind.short(),
        100.0 * load,
        if dropped > 0 {
            format!(" · {dropped} blocks dropped")
        } else {
            String::new()
        }
    )
}

/// `kinds`, only those in `only` when it names any (`scan --only`).
fn only_these(
    kinds: Vec<decsat_engine::DecoderKind>,
    only: &[decsat_engine::DecoderKind],
) -> Vec<decsat_engine::DecoderKind> {
    if only.is_empty() {
        kinds
    } else {
        kinds.into_iter().filter(|k| only.contains(k)).collect()
    }
}

/// A `scan --decode` VFO: `kind` on the carrier at `offset_hz`, `bw` wide
/// (a BGAN one widened for its receiver). Recording into `out` when given;
/// without it nothing is written — the decoded data is only reported.
fn scan_vfo(
    name: String,
    offset_hz: f64,
    bw: f64,
    kind: decsat_engine::DecoderKind,
    symbol_rate: Option<f64>,
    out: Option<&std::path::Path>,
) -> decsat_engine::VfoSettings {
    use decsat_engine::DecoderKind;
    let bw = match kind {
        DecoderKind::Bgan => bw.max(decsat_engine::bgan::spec::BGAN_VFO_BW),
        DecoderKind::Stdc => bw.max(STDC_VFO_BW),
        // Its own width, not the room there is: in a wider VFO the
        // receiver takes in the channels 5 kHz either side and never locks.
        DecoderKind::Aero => decsat_engine::aero::vfo_width(symbol_rate),
        _ => bw,
    };
    let mut s = decsat_engine::VfoSettings::new(name, offset_hz, bw, kind);
    s.symbol_rate = symbol_rate;
    s.voice_auto = false;
    if let Some(dir) = out {
        // As `decode --out`: record throughout, IP as PCAP.
        s.record = true;
        s.pcap = true;
        s.record_dir = dir.to_path_buf();
    }
    s
}

/// The decoders to try on what Identify found: DVB-S2 and the modems it
/// names by their framing; for a plain BPSK/QPSK carrier with no framing
/// found, the K = 7 Viterbi decoder (it finds a convolutional code's rate
/// blind, or says there is none); nothing for the rest.
fn decoders_for(ident: &decsat_engine::Identification) -> Vec<decsat_engine::DecoderKind> {
    use decsat_engine::identify::ConstellationGuess;
    use decsat_engine::{DecoderKind, Verdict};
    match &ident.verdict {
        Verdict::DvbS2(d) if d.unconfirmed_spacing.is_none() => vec![DecoderKind::Dvbs2Ip],
        // An Inmarsat BGAN forward carrier (its bearer's unique word found).
        Verdict::NotDvbS2 { hint } if decsat_engine::names_bgan(hint) => {
            vec![DecoderKind::Bgan]
        }
        // An Inmarsat-C TDM (its unique word found).
        Verdict::NotDvbS2 { hint } if decsat_engine::names_stdc(hint) => {
            vec![DecoderKind::Stdc]
        }
        // An Inmarsat Classic Aero channel (its checksums good).
        Verdict::NotDvbS2 { hint } if decsat_engine::names_aero(hint) => {
            vec![DecoderKind::Aero]
        }
        // An Intelsat 19 DAMA outbound: its own decoder; a call channel of
        // that network: none (its voice is encrypted).
        Verdict::NotDvbS2 { hint } if decsat_engine::names_is19(hint) => {
            vec![DecoderKind::Is19Outbound]
        }
        Verdict::NotDvbS2 { hint } if decsat_engine::names_is19_call(hint) => Vec::new(),
        // A satellite beacon with telemetry: the beacon decoder.
        Verdict::NotDvbS2 { hint } if decsat_engine::names_beacon(hint) => {
            vec![DecoderKind::Beacon]
        }
        // A TDMA carrier's bursts: the burst analyser reads them.
        _ if ident.bursts.is_some() => vec![DecoderKind::Tdma],
        // Bi-phase chips on their own: a beacon's subcarrier sideband.
        _ if ident.biphase => Vec::new(),
        Verdict::NotDvbS2 { hint } => {
            // Rust note: the hint is a sentence for people; these are the
            // names Identify puts in it when a decoder can read the carrier.
            if decsat_engine::names_tpc(hint) {
                vec![DecoderKind::Tpc2964]
            } else if hint.contains("FastLink") {
                vec![DecoderKind::FastLink]
            } else if hint.contains("DVB-S (") {
                // "Possibly": DVB-S's inner code is the same K = 7 code as
                // many SCPC modems', so try both.
                vec![DecoderKind::DvbsTs, DecoderKind::Viterbi]
            } else if matches!(
                ident.constellation,
                Some(ConstellationGuess::Bpsk | ConstellationGuess::Qpsk)
            ) {
                vec![DecoderKind::Viterbi]
            } else {
                Vec::new()
            }
        }
        _ => Vec::new(),
    }
}

struct SynthArgs {
    out: PathBuf,
    rate: f64,
    symbol_rate: f64,
    alpha: f64,
    offset: f64,
    esn0: f64,
    seconds: f64,
    seed: u64,
}

/// xorshift64*: a few lines, reproducible, and good enough for test signals.
/// (Not for anything that needs cryptographic or statistical rigour.)
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Uniform in [0, 1).
    fn next_f64(&mut self) -> f64 {
        // Top 53 bits give a double with full mantissa precision.
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// One standard normal pair, Box–Muller.
    fn next_gaussian_pair(&mut self) -> (f64, f64) {
        let u1 = self.next_f64().max(f64::MIN_POSITIVE);
        let u2 = self.next_f64();
        let r = (-2.0 * u1.ln()).sqrt();
        let th = std::f64::consts::TAU * u2;
        (r * th.cos(), r * th.sin())
    }
}

fn synth(a: SynthArgs) -> Result<()> {
    use decsat_core::Iq;
    use decsat_dsp::{Fir, rrc_taps};
    use decsat_io::IqFileWriter;

    let fmt = format_from_path(&a.out).unwrap_or(SampleFormat::Cs8);
    let sps_exact = a.rate / a.symbol_rate;
    let sps = sps_exact.round();
    if (sps_exact - sps).abs() > 1e-6 {
        bail!(
            "rate / symbol_rate must be a whole number for now (got {sps_exact:.4}); \
             fractional resampling arrives in M1"
        );
    }
    if sps < 2.0 {
        bail!("need at least 2 samples per symbol (got {sps})");
    }
    let sps_i = sps as usize;

    let mut rng = Rng(a.seed | 1);
    let mut shaper = Fir::new(rrc_taps(sps, a.alpha, 16));
    let mut writer = IqFileWriter::create(&a.out, fmt)?;

    let total_symbols = (a.seconds * a.symbol_rate).round() as usize;
    // Es/N0 -> per-sample noise sigma. Signal power is normalised to 1 below.
    let n0 = 10f64.powf(-a.esn0 / 10.0);
    let sigma = (n0 / 2.0).sqrt();
    // Keep well clear of full scale so cs8 does not clip on peaks.
    let amplitude = 0.35;
    let dphi = std::f64::consts::TAU * a.offset / a.rate;

    let mut phase = 0.0f64;
    let mut block: Vec<Iq> = Vec::with_capacity(sps_i * 1024);
    let mut shaped: Vec<Iq> = Vec::with_capacity(sps_i * 1024);

    for chunk_start in (0..total_symbols).step_by(1024) {
        let n = 1024.min(total_symbols - chunk_start);
        block.clear();
        for _ in 0..n {
            // Gray-mapped QPSK on the diagonals, unit average power.
            let bits = self_next_two_bits(&mut rng);
            let s = match bits {
                0 => Iq::new(
                    std::f32::consts::FRAC_1_SQRT_2,
                    std::f32::consts::FRAC_1_SQRT_2,
                ),
                1 => Iq::new(
                    -std::f32::consts::FRAC_1_SQRT_2,
                    std::f32::consts::FRAC_1_SQRT_2,
                ),
                2 => Iq::new(
                    -std::f32::consts::FRAC_1_SQRT_2,
                    -std::f32::consts::FRAC_1_SQRT_2,
                ),
                _ => Iq::new(
                    std::f32::consts::FRAC_1_SQRT_2,
                    -std::f32::consts::FRAC_1_SQRT_2,
                ),
            };
            // Upsample: the symbol, then sps-1 zeros for the shaper to fill in.
            block.push(s);
            for _ in 1..sps_i {
                block.push(Iq::new(0.0, 0.0));
            }
        }

        shaped.clear();
        shaper.process(&block, &mut shaped);

        // Zero-stuffing divides the power by sps; sqrt(sps) puts it back.
        let gain = (amplitude * sps.sqrt()) as f32;
        for s in shaped.iter_mut() {
            let (nr, ni) = rng.next_gaussian_pair();
            let noise = Iq::new((sigma * nr) as f32, (sigma * ni) as f32) * amplitude as f32;
            let rot = Iq::new(phase.cos() as f32, phase.sin() as f32);
            *s = *s * gain * rot + noise;
            phase += dphi;
            if phase > std::f64::consts::TAU {
                phase -= std::f64::consts::TAU;
            }
        }
        writer.write(&shaped)?;
    }

    writer.finish()?;
    println!(
        "wrote {} — {:.3} s, {:.0} S/s, {:.0} sym/s ({} sps), alpha {:.2}, \
         offset {:+.0} Hz, Es/N0 {:.1} dB, {:?}",
        a.out.display(),
        a.seconds,
        a.rate,
        a.symbol_rate,
        sps_i,
        a.alpha,
        a.offset,
        a.esn0,
        fmt
    );
    Ok(())
}

/// Two fresh bits from the generator (one QPSK symbol).
fn self_next_two_bits(rng: &mut Rng) -> u8 {
    (rng.next_u64() & 0b11) as u8
}

fn modcods() -> Result<()> {
    println!(
        "{:>3}  {:<10} {:>6}  {:>9}  {:>9}",
        "idx", "mod", "rate", "K(64800)", "K(16200)"
    );
    for m in s2_modcod_table() {
        let short = decsat_core::modcod::s2_modcod(m.index, FecFrame::Short)
            .map(|s| s.k_approx())
            .unwrap_or(0);
        println!(
            "{:>3}  {:<10} {:>6}  {:>9}  {:>9}",
            m.index,
            m.modulation.name(),
            m.rate.to_string(),
            m.k_approx(),
            short
        );
    }
    println!("\n28 DVB-S2 MODCODs (EN 302 307-1 Table 12).\n");
    println!(
        "{:>3}  {:<16} {:>8}  {:<7} {:>6}",
        "PLS", "MODCOD", "LDPC", "FECFRAME", "K"
    );
    for m in s2x_modcod_table() {
        println!(
            "{:>3}  {:<16} {:>8}  {:<7} {:>7}",
            m.index,
            m.to_string(),
            m.rate.to_string(),
            if m.frame == FecFrame::Short {
                "short"
            } else {
                "normal"
            },
            m.k_approx()
        );
    }
    println!(
        "\n{} DVB-S2X MODCODs (EN 302 307-2 Table 17a), by PLS code with pilots off.",
        s2x_modcod_table().len()
    );
    Ok(())
}

fn analyse(file: PathBuf, format: Option<SampleFormat>, rate: f64, blocks: usize) -> Result<()> {
    // A WAV file's header gives both; otherwise the flags or the extension.
    let (fmt, rate) = capture_format_rate(&file, format, Some(rate))?;

    const FFT: usize = 4096;
    let reader = IqFileReader::open(&file, fmt, rate, FFT * 16)
        .with_context(|| format!("opening {}", file.display()))?;
    println!("source: {}", reader.describe());

    let mut rx = Receiver::new(
        Box::new(reader),
        RxConfig {
            sample_rate: rate,
            ..Default::default()
        },
        FFT,
    );

    let mut total = 0usize;
    let mut block = 0usize;
    let mut last: Option<decsat_engine::BandEstimate> = None;
    while let Some(snap) = rx.step()? {
        total += snap.samples;
        block += 1;

        let rms = (snap.scatter.iter().map(|s| s.norm_sqr()).sum::<f32>()
            / snap.scatter.len().max(1) as f32)
            .sqrt();

        match estimate_band(&snap.spectrum_db, rate, 0.99) {
            Some(b) => {
                println!(
                    "block {block:>4}: rms {rms:>7.4}  centre {:>+8.1} kHz  \
                     bw(99%) {:>7.1} kHz  Rs ~{:>7.1} kS/s  S/N {:>5.1} dB",
                    b.center_hz / 1e3,
                    b.bandwidth_hz / 1e3,
                    b.symbol_rate_hz / 1e3,
                    b.snr_db,
                );
                last = Some(b);
            }
            None => println!("block {block:>4}: rms {rms:>7.4}  (no spectrum)"),
        }

        if blocks != 0 && block >= blocks {
            break;
        }
    }

    println!(
        "read {total} samples ({:.3} s at {:.3} MS/s)",
        total as f64 / rate,
        rate / 1e6
    );
    if let Some(b) = last {
        // Deliberately no roll-off estimate here: a 99 % occupied bandwidth is
        // narrower than the true (1 + alpha) * Rs width, because the RRC skirts
        // carry little power, so alpha derived from it reads systematically low
        // (measured ~0.14 for a true 0.20). M1 identifies the roll-off properly
        // by sweeping matched filters and taking the best timing-error metric.
        println!(
            "suggest: --symbol-rate {:.0} --offset {:.0}; \
             blind acquisition in M1 will refine this",
            b.symbol_rate_hz, b.center_hz,
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn carriers_in_two_takes_are_kept() {
        let c = |f: f64, db: f32| decsat_engine::Carrier {
            center_hz: f,
            bandwidth_hz: 1500.0,
            symbol_rate_hz: 1200.0,
            snr_db: db,
            narrow: false,
            rough: false,
        };
        let takes = vec![
            vec![c(6000.0, 19.0), c(56_100.0, 6.4)],
            vec![c(6010.0, 19.5), c(30_000.0, 6.1)],
            vec![c(5990.0, 19.2), c(56_050.0, 6.9)],
        ];
        let kept = carriers_seen_twice(&takes);
        // The weak carrier seen twice stays, at its best; the one-off goes.
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].snr_db, 19.5);
        assert_eq!(kept[1].center_hz, 56_050.0);
        // A carrier first seen apart, then drawn together by a stronger
        // take between: one carrier, not two.
        let takes = vec![
            vec![c(20_000.0, 10.0)],
            vec![c(20_900.0, 10.0)],
            vec![c(20_900.0, 10.0)],
            vec![c(20_400.0, 12.0)],
        ];
        let kept = carriers_seen_twice(&takes);
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert_eq!(kept[0].center_hz, 20_400.0);
    }

    /// With many takes (a whole capture read), a carrier in two of 24 is a
    /// stray of noise; one in five, a part-time or weak carrier, stays.
    #[test]
    fn many_takes_ask_one_in_eight() {
        let c = |f: f64| decsat_engine::Carrier {
            center_hz: f,
            bandwidth_hz: 1500.0,
            symbol_rate_hz: 1200.0,
            snr_db: 10.0,
            narrow: false,
            rough: false,
        };
        let takes: Vec<Vec<_>> = (0..24)
            .map(|k| {
                let mut t = vec![c(0.0)];
                if k < 2 {
                    t.push(c(30_000.0));
                }
                if k % 5 == 0 {
                    t.push(c(60_000.0));
                }
                t
            })
            .collect();
        let kept: Vec<f64> = carriers_seen_twice(&takes)
            .iter()
            .map(|c| c.center_hz)
            .collect();
        assert_eq!(kept, [0.0, 60_000.0]);
    }

    /// Where a part-time carrier was seen, across the capture's loop.
    #[test]
    fn on_air_is_where_it_was_seen() {
        let o = OnAir {
            seen: vec![450, 500, 550],
            reach: 30,
            len: 1000,
        };
        assert!(o.covers(470) && o.covers(1520) && !o.covers(300) && !o.covers(1300));
        assert_eq!(o.listen_at(), 500);
        // Seen at the end and the start: near both, through the seam.
        let o = OnAir {
            seen: vec![990, 5],
            reach: 30,
            len: 1000,
        };
        assert!(o.covers(1010) && o.covers(970) && !o.covers(500));
    }
    use decsat_engine::bgan::spec::BGAN_VFO_BW;
    use decsat_engine::{DecoderKind, Verdict, VfoSettings};

    /// What Identify says of a BGAN forward carrier.
    fn bgan_ident() -> decsat_engine::Identification {
        let mut id = decsat_engine::identify(&vec![decsat_core::Iq::new(0.0, 0.0); 8192], 1.0);
        id.verdict = Verdict::NotDvbS2 {
            hint: "16QAM, Inmarsat BGAN forward (F80T4.5X-8B: unique word every 12 096 \
                   symbols, level L3) — the BGAN decoder reads it"
                .into(),
        };
        id.constellation = Some(decsat_engine::ConstellationGuess::Qam16);
        id
    }

    #[test]
    fn a_bgan_carrier_gets_the_bgan_decoder() {
        assert_eq!(decoders_for(&bgan_ident()), vec![DecoderKind::Bgan]);
    }

    #[test]
    fn an_aero_carrier_gets_the_aero_decoder() {
        let mut id = bgan_ident();
        id.verdict = Verdict::NotDvbS2 {
            hint: "A-BPSK, Inmarsat Classic Aero P 600 bit/s channel, the Aero decoder \
                   reads it (its signal units' checksums are good)"
                .into(),
        };
        id.constellation = Some(decsat_engine::ConstellationGuess::Bpsk);
        assert_eq!(decoders_for(&id), vec![DecoderKind::Aero]);
        let vfo = |rs| scan_vfo("#0".into(), 0.0, 2e3, DecoderKind::Aero, Some(rs), None);
        assert_eq!(vfo(600.0).bandwidth_hz, 4000.0);
        assert_eq!(vfo(5250.0).bandwidth_hz, 12_000.0);
    }

    #[test]
    fn only_keeps_the_decoders_asked_for() {
        let both = vec![DecoderKind::DvbsTs, DecoderKind::Viterbi];
        assert_eq!(only_these(both.clone(), &[]), both);
        assert_eq!(
            only_these(both.clone(), &[DecoderKind::Viterbi]),
            vec![DecoderKind::Viterbi]
        );
        assert!(only_these(both, &[DecoderKind::Bgan]).is_empty());
        assert_eq!(
            only_these(decoders_for(&bgan_ident()), &[DecoderKind::Bgan]),
            vec![DecoderKind::Bgan]
        );
    }

    #[test]
    fn without_out_nothing_is_recorded() {
        // As `scan --decode` has always made its VFOs.
        let s = scan_vfo(
            "#3".into(),
            1e3,
            50e3,
            DecoderKind::Viterbi,
            Some(40e3),
            None,
        );
        let plain = VfoSettings::new("#3", 1e3, 50e3, DecoderKind::Viterbi);
        assert!(!s.record && !s.pcap);
        assert_eq!(s.record_dir, plain.record_dir);
        assert_eq!(s.bandwidth_hz, 50e3);
        assert_eq!(s.symbol_rate, Some(40e3));
        assert!(!s.voice_auto);
    }

    #[test]
    fn with_out_everything_is_recorded_there() {
        let dir = std::path::Path::new("/tmp/bgan-out");
        let s = scan_vfo("#0".into(), 0.0, 192e3, DecoderKind::Bgan, None, Some(dir));
        assert!(s.record && s.pcap);
        assert_eq!(s.record_dir, dir);
    }

    #[test]
    fn a_bgan_vfo_is_widened_for_its_receiver() {
        let s = scan_vfo("#0".into(), 0.0, 192e3, DecoderKind::Bgan, None, None);
        assert_eq!(s.bandwidth_hz, BGAN_VFO_BW);
        let s = scan_vfo("#0".into(), 0.0, 300e3, DecoderKind::Bgan, None, None);
        assert_eq!(s.bandwidth_hz, 300e3);
    }

    #[test]
    fn a_progress_line_names_the_carrier_and_its_decoder() {
        let line = scan_progress(
            9,
            -1000.3e3,
            DecoderKind::Bgan,
            "locked — Es/N0 8.5 dB, 94/192 blocks, UW L3",
            0.54,
            0,
        );
        assert_eq!(
            line,
            "  #9     -1000.3 kHz  BGAN   locked — Es/N0 8.5 dB, 94/192 blocks, UW L3 · CPU 54 %"
        );
        let line = scan_progress(2, 5e3, DecoderKind::Bgan, "searching", 1.2, 7);
        assert!(line.ends_with("· CPU 120 % · 7 blocks dropped"), "{line}");
    }

    #[test]
    fn only_and_out_need_decode() {
        let parse = |args: &[&str]| Cli::try_parse_from(args).map(|_| ());
        assert!(parse(&["decsat", "scan", "x.wav", "--only", "bgan"]).is_err());
        assert!(parse(&["decsat", "scan", "x.wav", "--out", "o"]).is_err());
        assert!(
            parse(&[
                "decsat", "scan", "x.wav", "--decode", "--only", "bgan,ip", "--out", "o"
            ])
            .is_ok()
        );
        let Command::Scan { only, out, .. } = Cli::try_parse_from([
            "decsat", "scan", "x.wav", "--decode", "--only", "bgan,ip", "--only", "tpc",
        ])
        .unwrap()
        .command
        else {
            panic!("not scan");
        };
        assert_eq!(only, ["bgan", "ip", "tpc"]);
        assert_eq!(out, None);
    }
}
