// made by CasualArclamp
//! Unattended runs, for documentation screenshots and smoke tests (the same
//! idea as DecDRM's): `decsat-gui capture.cs8 --claim-carriers --after 8
//! --screenshot shot.png` opens the capture, drops a VFO on every detected
//! carrier, waits, saves a screenshot of the window and quits.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui;

#[derive(Debug, Default)]
pub struct Options {
    pub file: Option<PathBuf>,
    pub screenshot: Option<PathBuf>,
    /// Seconds after start to take the screenshot (or quit).
    pub after: Option<f64>,
    /// Claim every detected carrier with the default decoder.
    pub claim_carriers: bool,
    /// Claim them as a click on their bracket does: Identify, then the
    /// decoder for what it saw (`auto_pick`).
    pub claim_auto: bool,
    /// Select the n-th VFO (1-based) once claimed.
    pub select: Option<usize>,
    /// Start the HackRF tuned here, MHz (receive only).
    pub hackrf_mhz: Option<f64>,
    /// `--net URL --iq TYPE [--net-mhz MHZ]`: open a network IQ stream at
    /// start (with `--rate` and `--lo` as for the HackRF).
    pub net: Option<String>,
    /// `--sdrpp HOST[:PORT]`: connect to an SDR++ server at start and start
    /// its radio (`--net-mhz` is its tuning, `--lo` the LNB, `--iq` the
    /// samples on the link).
    pub sdrpp: Option<String>,
    /// `--remote HOST[:PORT] [--remote-radio KEY] [--remote-dumb]`: connect
    /// to a decsat-server at start (`--rate`, `--net-mhz` and `--lo` as for
    /// network IQ; `DECSAT_PASSWORD` if it needs one).
    pub remote: Option<String>,
    pub remote_radio: Option<String>,
    pub remote_dumb: bool,
    pub iq: Option<decsat_io::NetSample>,
    pub net_mhz: Option<f64>,
    /// Start the Fobos SDR tuned here, MHz (receive only). `--rate`, `--lo`
    /// and `--vga` (dB) apply to it too; `--lna` is its step, 0–3.
    pub fobos_mhz: Option<f64>,
    /// Start the Airspy tuned here, MHz (receive only). `--rate` and `--lo`
    /// apply to it too, and `--vga` is its gain step, 0–21.
    pub airspy_mhz: Option<f64>,
    /// Start the SDRplay RSP (an RSPduo in single-tuner mode) tuned here, MHz
    /// (receive only). `--rate` and `--lo` apply to it too; `--lna` is its LNA
    /// state and `--vga` its IF gain reduction, 20-59 dB.
    pub sdrplay_mhz: Option<f64>,
    /// Write the session log for this run (in the output folder), even on
    /// an unattended run that otherwise leaves the user's settings alone.
    pub session_log: bool,
    /// HackRF sample rate, MS/s.
    pub rate_msps: Option<f64>,
    /// HackRF RF amplifier on (+14 dB).
    pub amp: bool,
    /// HackRF IF (LNA) and baseband (VGA) gains, dB, for this run (the
    /// saved ones otherwise).
    pub lna_db: Option<u16>,
    pub vga_db: Option<u16>,
    /// The spectrum's FFT size for this run (`--fft N`: a power of two,
    /// 1024 to 65536).
    pub fft: Option<usize>,
    /// The part of the band shown (`--view LO_HZ:HI_HZ`, from the centre).
    pub view: Option<(f64, f64)>,
    /// LNB LO for the axis, MHz.
    pub lo_mhz: Option<f64>,
    /// The LNB's LO is above the band (C band): RF = LO − tuned.
    pub lo_high: bool,
    /// Turn a file's spectrum over.
    pub flip: bool,
    /// Decoder for claimed carriers (default Identify).
    pub decoder: Option<decsat_engine::DecoderKind>,
    /// `--decoder a,b,…`: one a claimed carrier, in frequency order (the
    /// last for any more); `decoder` is the first.
    pub decoders: Vec<decsat_engine::DecoderKind>,
    /// Open the TS analyser on the selected VFO.
    pub ts_viewer: bool,
    /// Open the DNS window on the selected VFO.
    pub dns_viewer: bool,
    /// Open the radar scope on the selected VFO, at this range (NM).
    pub radar_scope: bool,
    pub radar_range: Option<f32>,
    /// Pick this track (hex) on the radar scope.
    pub radar_track: Option<u16>,
    /// Hold the side panel scrolled this far down (px), for screenshots
    /// of the cards below the fold.
    pub panel_scroll: Option<f32>,
    /// Drop VFOs here (offset from the centre, Hz; and its width, Hz):
    /// `--vfo-at` once a VFO, each taking its place in a `--decoder` list.
    pub vfo_at: Vec<(f64, f64)>,
    /// Play the selected VFO's first multicast audio stream in the app.
    pub play_audio: bool,
    /// Feed the `--vfo-at` VFOs' IP live to Wireshark (▶ Live pressed).
    pub wireshark: bool,
    /// A frequency plan to show (unattended runs do not read the saved one).
    pub plan: Option<PathBuf>,
    /// Open the transmit panel (for screenshots: it is never armed).
    pub tx_panel: bool,
    /// Open the live radio's window.
    pub radio_panel: bool,
    /// Open the remote (client/server) window.
    pub remote_panel: bool,
    /// Tick the radio's bias tee (antenna-port power) for this run.
    pub bias_tee: bool,
    /// Divide the live radio's rate by this for the run (2, 4 … 64).
    pub decimate: Option<u32>,
    /// Open the survey and start it once the carriers are found.
    pub survey: bool,
    /// Open the About window.
    pub about: bool,
    /// Open the Ku-band beacon list.
    pub beacons: bool,
    /// The BISS key every claimed VFO is given.
    pub biss_key: Option<String>,
    /// Play the selected VFO's first service in the app once its PMT is in
    /// (and, with `--watch-after S`, S seconds into the run: mid-GOP, so a
    /// player starting from the last keyframe can be seen to).
    pub watch: bool,
    pub watch_after: f64,
}

impl Options {
    /// Parse `std::env::args_os()`: a file, then the flags above.
    pub fn from_args() -> Result<Self, String> {
        let mut o = Options::default();
        let mut args = std::env::args_os().skip(1);
        while let Some(a) = args.next() {
            match a.to_str() {
                Some("--screenshot") => {
                    o.screenshot = Some(args.next().ok_or("--screenshot needs a path")?.into());
                }
                Some("--after") => {
                    let v = args.next().ok_or("--after needs seconds")?;
                    o.after = Some(
                        v.to_str()
                            .and_then(|s| s.parse().ok())
                            .ok_or("--after needs a number of seconds")?,
                    );
                }
                Some("--claim-carriers") => o.claim_carriers = true,
                Some("--claim-auto") => {
                    o.claim_carriers = true;
                    o.claim_auto = true;
                }
                Some("--ts-viewer") => o.ts_viewer = true,
                Some("--dns-viewer") => o.dns_viewer = true,
                Some("--radar-scope") => o.radar_scope = true,
                Some("--radar-track") => {
                    let v = args
                        .next()
                        .ok_or("--radar-track needs a track number (hex)")?;
                    o.radar_track = Some(
                        v.to_str()
                            .and_then(|s| u16::from_str_radix(s, 16).ok())
                            .ok_or("--radar-track needs a track number (hex)")?,
                    );
                }
                Some("--panel-scroll") => {
                    let v = args.next().ok_or("--panel-scroll needs pixels")?;
                    o.panel_scroll = Some(
                        v.to_str()
                            .and_then(|s| s.parse().ok())
                            .ok_or("--panel-scroll needs a number of pixels")?,
                    );
                }
                Some("--radar-range") => {
                    let v = args.next().ok_or("--radar-range needs NM")?;
                    o.radar_range = Some(
                        v.to_str()
                            .and_then(|s| s.parse().ok())
                            .ok_or("--radar-range needs a number of NM")?,
                    );
                }
                Some("--vfo-at") => {
                    let v = args.next().ok_or("--vfo-at needs OFFSET_HZ[:BW_HZ]")?;
                    let v = v.to_str().unwrap_or_default();
                    let mut it = v.split(':').map(|x| x.trim().parse::<f64>().ok());
                    let at = it
                        .next()
                        .flatten()
                        .ok_or("--vfo-at needs OFFSET_HZ[:BW_HZ]")?;
                    let bw = it.next().flatten().unwrap_or(20e3);
                    o.vfo_at.push((at, bw));
                }
                Some("--play-audio") => o.play_audio = true,
                Some("--watch") => o.watch = true,
                Some("--watch-after") => {
                    let v = args.next().ok_or("--watch-after needs seconds")?;
                    o.watch = true;
                    o.watch_after = v
                        .to_str()
                        .and_then(|s| s.parse().ok())
                        .ok_or("--watch-after needs seconds")?;
                }
                Some("--biss-key") => {
                    let v = args.next().ok_or("--biss-key needs a key")?;
                    o.biss_key = Some(v.to_string_lossy().into_owned());
                }
                Some("--wireshark") => o.wireshark = true,
                Some("--session-log") => o.session_log = true,
                Some("--amp") => o.amp = true,
                Some("--view") => {
                    let v = args.next().ok_or("--view needs LO_HZ:HI_HZ")?;
                    o.view = Some(
                        v.to_str()
                            .and_then(|s| s.split_once(':'))
                            .and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?)))
                            .filter(|(a, b): &(f64, f64)| b > a)
                            .ok_or("--view takes LO_HZ:HI_HZ from the centre, low first")?,
                    );
                }
                Some("--fft") => {
                    let v = args.next().ok_or("--fft needs a size")?;
                    o.fft = Some(
                        v.to_str()
                            .and_then(|s| s.parse::<usize>().ok())
                            .filter(|n| n.is_power_of_two() && (1024..=65_536).contains(n))
                            .ok_or("--fft takes a power of two, 1024 to 65536")?,
                    );
                }
                Some("--lna") => {
                    let v = args.next().ok_or("--lna needs dB")?;
                    o.lna_db = Some(
                        v.to_str()
                            .and_then(|s| s.parse().ok())
                            .ok_or("--lna takes 0–40 dB (a Fobos: its step, 0–3)")?,
                    );
                }
                Some("--vga") => {
                    let v = args.next().ok_or("--vga needs dB")?;
                    o.vga_db = Some(
                        v.to_str()
                            .and_then(|s| s.parse().ok())
                            .ok_or("--vga takes 0–62 dB")?,
                    );
                }
                Some("--decoder") => {
                    let v = args.next().ok_or("--decoder needs a name")?;
                    let v = v.to_str().unwrap_or_default().to_ascii_lowercase();
                    // A list gives each claimed carrier its own.
                    for name in v.split(',') {
                        o.decoders.push(decoder_by_name(name.trim()).ok_or(
                            "--decoder takes id, ip, ts, dvbs, tpc, cdm600, cdm570, trunk, auto, fastlink, \
                             viterbi, cid, psk, tdma, is19, bgan, bgan-narrow, aero, rec or spec (or a comma-separated list of them, \
                             one a claimed carrier)",
                        )?);
                    }
                    o.decoder = o.decoders.first().copied();
                }
                Some("--plan") => {
                    o.plan = Some(PathBuf::from(args.next().ok_or("--plan needs a file")?));
                }
                Some("--tx-panel") => o.tx_panel = true,
                Some("--radio-panel") => o.radio_panel = true,
                Some("--remote-panel") => o.remote_panel = true,
                Some("--bias-tee") => o.bias_tee = true,
                Some("--decimate") => {
                    let v = args.next().ok_or("--decimate needs a factor")?;
                    o.decimate = Some(
                        v.to_str()
                            .and_then(|s| s.parse().ok())
                            .ok_or("--decimate: 1, 2, 4 … 64")?,
                    );
                }
                Some("--about") => o.about = true,
                Some("--beacons") => o.beacons = true,
                Some("--survey") => o.survey = true,
                Some("--select") => {
                    let v = args.next().ok_or("--select needs a VFO number")?;
                    o.select = Some(
                        v.to_str()
                            .and_then(|s| s.parse().ok())
                            .ok_or("--select needs a VFO number")?,
                    );
                }
                Some("--remote") => {
                    let v = args.next().ok_or("--remote needs an address")?;
                    o.remote = Some(v.to_string_lossy().into_owned());
                }
                Some("--remote-radio") => {
                    let v = args.next().ok_or("--remote-radio needs a name")?;
                    o.remote_radio = Some(v.to_string_lossy().into_owned());
                }
                Some("--remote-dumb") => o.remote_dumb = true,
                Some("--sdrpp") => {
                    let v = args.next().ok_or("--sdrpp needs an address")?;
                    o.sdrpp = Some(v.to_string_lossy().into_owned());
                }
                Some("--net") => {
                    let v = args.next().ok_or("--net needs a URL")?;
                    o.net = Some(v.to_string_lossy().into_owned());
                }
                Some("--iq") => {
                    let v = args.next().ok_or("--iq needs a sample type")?;
                    o.iq = Some(
                        v.to_str()
                            .and_then(decsat_io::NetSample::parse)
                            .ok_or("--iq: int8, uint8, int16, int32 or float32")?,
                    );
                }
                Some(
                    flag @ ("--hackrf" | "--fobos" | "--airspy" | "--sdrplay" | "--rate" | "--lo"
                    | "--net-mhz"),
                ) => {
                    let v: f64 = args
                        .next()
                        .and_then(|v| v.to_str().and_then(|s| s.parse().ok()))
                        .ok_or_else(|| format!("{flag} needs a number"))?;
                    match flag {
                        "--hackrf" => o.hackrf_mhz = Some(v),
                        "--fobos" => o.fobos_mhz = Some(v),
                        "--airspy" => o.airspy_mhz = Some(v),
                        "--sdrplay" => o.sdrplay_mhz = Some(v),
                        "--rate" => o.rate_msps = Some(v),
                        "--net-mhz" => o.net_mhz = Some(v),
                        _ => o.lo_mhz = Some(v),
                    }
                }
                Some("--lo-high") => o.lo_high = true,
                Some("--flip") => o.flip = true,
                Some(s) if s.starts_with("--") => return Err(format!("unknown option {s}")),
                _ => o.file = Some(a.into()),
            }
        }
        if o.screenshot.is_some() && o.after.is_none() {
            o.after = Some(5.0);
        }
        Ok(o)
    }
}

fn decoder_by_name(name: &str) -> Option<decsat_engine::DecoderKind> {
    use decsat_engine::DecoderKind::*;
    Some(match name {
        "id" | "identify" => Identify,
        "ip" | "gse" => Dvbs2Ip,
        "ns4" => Ns4,
        "ts" => Dvbs2Ts,
        "dvbs" => DvbsTs,
        "tpc" | "tpc2964" => Tpc2964,
        "cdm600" | "cdm600-voice" | "cdm" => Cdm600Voice,
        "fastlink" | "fl" => FastLink,
        "viterbi" | "vit" => Viterbi,
        "cdm570" | "570" => Cdm570,
        "trunk" | "cdm570-trunk" => Cdm570Trunk,
        "auto" | "cdm-auto" => CdmAuto,
        "cid" | "carrier-id" => CarrierId,
        "psk" => PskSymbols,
        "tdma" => Tdma,
        "pool" | "return-pool" => ReturnPool,
        "is19" | "is19-outbound" | "i19" => Is19Outbound,
        "bgan" | "inmarsat" => Bgan,
        "bgan-narrow" | "bgan-n" | "f80t1q" => BganNarrow,
        "aero" => Aero,
        "gmr2" | "gmr2+" | "isatphone" => Gmr2,
        "stdc" | "std-c" | "inmarsat-c" => Stdc,
        "beacon" | "tlm" | "telemetry" => Beacon,
        "p3" | "p3-beacon" | "qo100" | "ao40" => P3Beacon,
        "hs" | "hs-beacon" | "hsmodem" | "multimedia" => HsBeacon,
        "barker" | "b11" | "barker-tdm" => BarkerTdm,
        "rec" | "iq" => IqRecord,
        "spec" | "spectrum" => Spectrum,
        _ => return None,
    })
}

/// Drives an unattended run.
pub struct Automation {
    start: Instant,
    after: Option<f64>,
    screenshot: Option<PathBuf>,
    requested_at: Option<Instant>,
    pub claim_carriers: bool,
    pub claim_auto: bool,
    pub claimed: bool,
    /// Start the survey once the carriers are found (see `--survey`).
    pub survey: bool,
    pub select: Option<usize>,
    pub ts_viewer: bool,
    pub dns_viewer: bool,
    pub radar_scope: bool,
    pub radar_range: Option<f32>,
    pub radar_track: Option<u16>,
    pub panel_scroll: Option<f32>,
    /// The part of the band shown, Hz from the centre (see `--view`).
    pub view: Option<(f64, f64)>,
    pub vfo_at: Vec<(f64, f64)>,
    pub play_audio: bool,
    pub audio_started: bool,
    pub biss_key: Option<String>,
    pub watch: bool,
    pub watch_after: f64,
    pub watch_started: bool,
    pub wireshark: bool,
    /// Each claimed carrier's decoder (`--decoder a,b,…`).
    pub decoders: Vec<decsat_engine::DecoderKind>,
}

impl Automation {
    pub fn new(o: &Options) -> Self {
        Automation {
            start: Instant::now(),
            after: o.after,
            screenshot: o.screenshot.clone(),
            requested_at: None,
            claim_carriers: o.claim_carriers,
            claim_auto: o.claim_auto,
            survey: o.survey,
            claimed: false,
            select: o.select,
            ts_viewer: o.ts_viewer,
            dns_viewer: o.dns_viewer,
            radar_scope: o.radar_scope,
            radar_range: o.radar_range,
            panel_scroll: o.panel_scroll,
            view: o.view,
            radar_track: o.radar_track,
            vfo_at: o.vfo_at.clone(),
            play_audio: o.play_audio,
            audio_started: false,
            biss_key: o.biss_key.clone(),
            watch: o.watch,
            watch_after: o.watch_after,
            watch_started: false,
            wireshark: o.wireshark,
            decoders: o.decoders.clone(),
        }
    }

    pub fn active(&self) -> bool {
        self.after.is_some()
    }

    /// Seconds since the run started.
    pub fn elapsed(&self) -> f64 {
        self.start.elapsed().as_secs_f64()
    }

    pub fn tick(&mut self, ctx: &egui::Context) {
        let Some(after) = self.after else { return };
        let now = Instant::now();
        if now.duration_since(self.start).as_secs_f64() < after {
            return;
        }
        match (&self.screenshot, self.requested_at) {
            (Some(_), None) => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
                self.requested_at = Some(now);
            }
            (Some(_), Some(t)) if now.duration_since(t) < Duration::from_secs(3) => {}
            (Some(_), Some(_)) => {
                eprintln!("screenshot not delivered; quitting");
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            (None, _) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
        }
    }

    /// Save a delivered screenshot and quit.
    pub fn handle_screenshot(&mut self, ctx: &egui::Context) {
        let Some(path) = self.screenshot.clone() else {
            return;
        };
        let image = ctx.input(|i| {
            i.raw.events.iter().find_map(|e| match e {
                egui::Event::Screenshot {
                    image, user_data, ..
                } if !crate::snapshot::is_ours(user_data) => Some(image.clone()),
                _ => None,
            })
        });
        let Some(image) = image else { return };
        let rgba: Vec<u8> = image.pixels.iter().flat_map(|c| c.to_array()).collect();
        let (w, h) = (image.size[0] as u32, image.size[1] as u32);
        match image::save_buffer(&path, &rgba, w, h, image::ColorType::Rgba8) {
            Ok(()) => eprintln!("screenshot saved to {}", path.display()),
            Err(e) => eprintln!("cannot save screenshot {}: {e}", path.display()),
        }
        self.screenshot = None;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }
}
