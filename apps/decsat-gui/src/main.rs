// made by CasualArclamp
// Hide the console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! DecSAT desktop GUI: an SDR++-style wideband waterfall with VFOs, each
//! running a decoder of your choice.

mod about;
mod adsb_names;
mod auto_pick;
mod automation;
mod band_view;
mod barker_card;
mod beacon_card;
mod beacon_list;
mod bgan_card;
mod biss_memory;
mod carrier_caps;
mod constellation;
mod decimation;
mod dns_viewer;
mod filename;
mod format;
mod freq_display;
mod freqplan;
mod hs_card;
mod lnb;
mod narrow_card;
mod orbit;
mod p3_card;
mod player;
#[cfg(feature = "pluto")]
mod pluto_panel;
mod prefs;
mod radar_airports;
mod radar_map;
mod radar_scope;
mod radio;
mod remote_panel;
mod row_pacer;
mod sdrpp_panel;
mod session;
mod session_log;
mod side_panel;
mod snapshot;
mod streamreader_panel;
mod survey;
mod sweep_overview;
mod top_bar;
mod transmit;
mod ts_viewer;
mod tv;
mod tv_info;
mod waterfall;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use decsat_core::SampleFormat;
use decsat_engine::{
    DecoderKind, Engine, EngineOptions, FrontStatus, SourceState, VfoId, VfoStatus,
};
use decsat_io::IqFileReader;
use eframe::egui::{self, RichText};

use band_view::{Action, BandInput, BandView, UiVfo};
use waterfall::{History, RingImage};

fn main() -> eframe::Result {
    // `--version` alone: print it and stop (the release workflow checks it).
    // `env!` reads a variable at compile time; Cargo sets this one from
    // `[workspace.package].version`.
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("decsat-gui {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    prefs::load();
    let opts = match automation::Options::from_args() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("decsat-gui: {e}");
            eprintln!(
                "usage: decsat-gui [capture] [--hackrf MHZ | --fobos MHZ | --airspy MHZ | --sdrplay MHZ | --remote HOST[:PORT] [--remote-radio KEY] [--remote-dumb] | --sdrpp HOST[:PORT] [--net-mhz MHZ]] [--rate MSPS] [--lo MHZ] [--plan FILE.json] [--claim-carriers] \
                 [--claim-auto] [--vfo-at OFFSET_HZ[:BW_HZ]] [--decoder id|ip|ts|dvbs|tpc|cdm600|cdm570|trunk|auto|fastlink|viterbi|cid|is19|bgan|aero|gmr2|stdc|beacon|p3|psk|tdma|pool|rec|spec[,…]] [--beacons] [--about] \
                 [--select N] [--view LO_HZ:HI_HZ] [--after SECS] [--screenshot OUT.png] [--ts-viewer] [--radar-scope] [--radar-range NM] \
                 [--radar-track HEX] [--play-audio] [--survey] [--tx-panel] [--radio-panel] [--remote-panel] [--bias-tee] [--decimate N] [--panel-scroll PX] [--lo-high] [--flip] [--amp] [--lna DB] [--vga DB] [--wireshark] [--session-log] [--biss-key KEY] [--watch] [--watch-after S]"
            );
            std::process::exit(2);
        }
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1400.0, 860.0])
            .with_min_inner_size([900.0, 560.0])
            .with_title(concat!("DecSAT v", env!("CARGO_PKG_VERSION")))
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "DecSAT",
        options,
        Box::new(move |cc| {
            cc.egui_ctx.set_theme(egui::Theme::Dark);
            // egui's proportional font has no arrows or ●; its bundled
            // monospace font does, so let text fall back to it.
            let mut fonts = egui::FontDefinitions::default();
            if let Some(f) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
                f.push("Hack".into());
            }
            cc.egui_ctx.set_fonts(fonts);
            let mut app = App {
                automation: automation::Automation::new(&opts),
                // Unattended runs (screenshots, claimed carriers) and
                // VFOs placed from the command line neither take nor
                // overwrite what the user last had.
                remember: opts.screenshot.is_none()
                    && opts.after.is_none()
                    && !opts.claim_carriers
                    && opts.vfo_at.is_empty(),
                ..App::default()
            };
            if app.remember {
                app.restore_session();
                app.tx = transmit::TxPanel::restored();
                if let Some(p) = prefs::freqplan_path(&app.satellite) {
                    app.load_plan(&p);
                }
            }
            if let Some(p) = &opts.plan {
                app.load_plan(p);
            }
            if let Some(n) = opts.fft {
                app.opts.fft_size = n;
            }
            app.tx.open |= opts.tx_panel;
            app.remote.open |= opts.remote_panel;
            #[cfg(feature = "hackrf")]
            {
                app.radio.open |= opts.radio_panel;
                // Before `--hackrf` and friends start the radio below.
                app.radio.settings.bias_tee |= opts.bias_tee;
            }
            if let Some(d) = opts.decimate {
                app.decimation = decsat_io::snap_decimation(d);
            }
            // PCAP parts and the session log, as last chosen.
            decsat_engine::fec::set_pcap_rotate_minutes(prefs::pcap_rotate_minutes());
            if (app.remember && prefs::session_log()) || opts.session_log {
                app.log.start(&prefs::output_dir());
            }
            app.beacon_window.open |= opts.beacons;
            app.about |= opts.about;
            // Claimed VFOs keep `VfoSettings::new`'s temp-dir output folder.
            if let Some(k) = opts.decoder {
                app.new_decoder = k;
            }
            app.lo_high_side |= opts.lo_high;
            app.flip_file = opts.flip;
            if let Some(p) = opts.file.clone() {
                // A recorded TS (`DecSAT file.ts`, or opened with it) plays.
                if tv::is_ts_file(&p) {
                    app.play_ts_file(p);
                } else {
                    app.open_file(p);
                }
            }
            #[cfg(feature = "hackrf")]
            if let Some(mhz) = opts.hackrf_mhz {
                app.radio.settings.center_hz = (mhz * 1e6).round() as u64;
                if let Some(r) = opts.rate_msps {
                    app.radio.settings.sample_rate = (r * 1e6).round() as u32;
                }
                app.radio.lnb_lo_mhz = opts.lo_mhz.unwrap_or(0.0);
                app.radio.settings.gains.amp |= opts.amp;
                if let Some(g) = opts.lna_db {
                    app.radio.settings.gains.lna_db = g;
                }
                if let Some(g) = opts.vga_db {
                    app.radio.settings.gains.vga_db = g;
                }
                // Rust note: `snapped` rounds the gains to the HackRF's own
                // steps (8 dB for the LNA, 2 for the VGA).
                app.radio.settings.gains = app.radio.settings.gains.snapped();
                app.radio.device = radio::Device::HackRf;
                app.start_radio();
            }
            #[cfg(feature = "fobos")]
            if let Some(mhz) = opts.fobos_mhz {
                let r = &mut app.radio;
                r.device = radio::Device::Fobos;
                r.settings.center_hz = (mhz * 1e6).round() as u64;
                if let Some(v) = opts.rate_msps {
                    r.fobos.sample_rate = (v * 1e6).round() as u32;
                }
                r.lnb_lo_mhz = opts.lo_mhz.unwrap_or(0.0);
                if let Some(g) = opts.lna_db {
                    r.fobos.gains.lna = g.min(3) as u8;
                }
                if let Some(g) = opts.vga_db {
                    r.fobos.gains.vga = (g / 2).min(31) as u8;
                }
                app.start_radio();
            }
            #[cfg(feature = "airspy")]
            if let Some(mhz) = opts.airspy_mhz {
                let r = &mut app.radio;
                r.device = radio::Device::Airspy;
                r.settings.center_hz = (mhz * 1e6).round() as u64;
                if let Some(v) = opts.rate_msps {
                    r.airspy.sample_rate = (v * 1e6).round() as u32;
                }
                r.lnb_lo_mhz = opts.lo_mhz.unwrap_or(0.0);
                if let Some(g) = opts.vga_db {
                    r.airspy.gains.step = g.min(21) as u8;
                }
                app.start_radio();
            }
            #[cfg(feature = "sdrplay")]
            if let Some(mhz) = opts.sdrplay_mhz {
                let r = &mut app.radio;
                r.device = radio::Device::Sdrplay;
                r.settings.center_hz = (mhz * 1e6).round() as u64;
                if let Some(v) = opts.rate_msps {
                    r.sdrplay.sample_rate = (v * 1e6).round() as u32;
                }
                r.lnb_lo_mhz = opts.lo_mhz.unwrap_or(0.0);
                // --lna is the LNA state, --vga the IF gain reduction in dB.
                if let Some(g) = opts.lna_db {
                    r.sdrplay.gains.lna = g.min(27) as u8;
                }
                if let Some(g) = opts.vga_db {
                    r.sdrplay.gains.gr = g.clamp(20, 59) as u8;
                }
                r.sdrplay.gains = r.sdrplay.gains.snapped();
                app.start_radio();
            }
            if let Some(addr) = opts.remote.clone() {
                app.remote.addr = addr;
                app.remote.selected = true;
                app.remote.smart = !opts.remote_dumb;
                if let Some(k) = opts.remote_radio.clone() {
                    app.remote.radio_key = k;
                }
                app.remote.bias_tee |= opts.bias_tee;
                if let Some(r) = opts.rate_msps {
                    app.remote.rate = r * 1e6;
                }
                if let Some(f) = opts.net_mhz {
                    app.remote.center_hz = f * 1e6;
                }
                app.remote.lo_hz = opts.lo_mhz.unwrap_or(0.0) * 1e6;
                if let Ok(p) = std::env::var("DECSAT_PASSWORD") {
                    app.remote.password = p;
                }
                app.start_remote(&cc.egui_ctx);
            }
            if let Some(url) = opts.net.clone() {
                app.net_url = url;
                if let Some(t) = opts.iq {
                    app.net_settings.sample = t;
                }
                if let Some(r) = opts.rate_msps {
                    app.net_settings.sample_rate = r * 1e6;
                }
                if let Some(f) = opts.net_mhz {
                    app.net_settings.center_hz = f * 1e6;
                }
                app.net_lo_hz = opts.lo_mhz.unwrap_or(0.0) * 1e6;
                // show the Network IQ window, so a screenshot has its status
                app.net_open = true;
                app.start_net();
            }
            if let Some(addr) = opts.sdrpp.clone() {
                app.sdrpp.addr = addr;
                if let Some(t) = opts
                    .iq
                    .and_then(|t| decsat_io::SdrppSample::parse(t.label()))
                {
                    app.sdrpp.sample = t;
                }
                if let Some(f) = opts.net_mhz {
                    app.sdrpp.center_hz = f * 1e6;
                }
                app.sdrpp.lo_hz = opts.lo_mhz.unwrap_or(0.0) * 1e6;
                // show the window, so a screenshot has the server's menu
                app.sdrpp.open = true;
                app.start_sdrpp();
            }
            Ok(Box::new(app))
        }),
    )
}

struct App {
    engine: Option<remote_panel::AnyEngine>,
    path: Option<PathBuf>,
    /// Source settings as the user has them, and as the running engine has them.
    sample_rate: f64,
    format: SampleFormat,
    rf_center_mhz: f64,
    opts: EngineOptions,
    applied: Option<(f64, SampleFormat, bool, bool)>,
    history: History,
    ring: RingImage,
    fine: crate::waterfall::FineImage,
    last_seq: u64,
    /// Rows collected from the engine and not yet drawn.
    row_pacer: row_pacer::Pacer<(Vec<f32>, Option<decsat_engine::zoom::ZoomRow>)>,
    front: FrontStatus,
    band: BandView,
    vfos: Vec<UiVfo>,
    statuses: BTreeMap<VfoId, VfoStatus>,
    /// What carriers have been heard to carry (ADS-B, radar), by RF: the
    /// chosen satellite's.
    carrier_caps: carrier_caps::CarrierCaps,
    /// The satellite the dish is on ("" for none named), the satellites
    /// named, whether a plan or labels are kept for none named, and the
    /// name being typed for a new one.
    satellite: String,
    /// The 📷 snapshot on its way, and where the band was drawn.
    snapshot: snapshot::Snapshot,
    /// The session log (off unless switched on).
    log: session_log::SessionLog,
    /// Orbital positions the carriers signal (NIT, RCS map), with names.
    orbit_found: Vec<orbit::Found>,
    satellites: Vec<String>,
    unnamed_kept: bool,
    satellite_edit: String,
    /// Every carrier in the span tried in turn.
    survey: survey::Survey,
    /// The About window is open.
    about: bool,
    /// The Ku-band beacon list, and whose beacons the waterfall marks
    /// ("auto", "none", "all" or a satellite's title).
    beacon_window: beacon_list::BeaconWindow,
    beacon_marks: String,
    /// What the marks were before All beacons was switched on, to go back to.
    beacon_marks_before: String,
    /// This frame's beacon marks, which have a line under them, and the
    /// satellites those point to (the toolbar and the waterfall share it).
    beacon_scene: beacon_list::Scene,
    /// Carriers claimed from their brackets: Identify, then their decoder.
    auto_pick: auto_pick::AutoPick,
    /// The beacon decoder's pointing tone.
    tone: beacon_card::ToneDriver,
    selected: Option<VfoId>,
    new_decoder: DecoderKind,
    names: u32,
    paused: bool,
    ts_viewer: ts_viewer::TsViewer,
    dns_viewer: dns_viewer::DnsViewer,
    /// The in-app player.
    tv: tv::TvWindow,
    /// "Auto play in DecSAT player": a VFO that locks is played at once.
    tv_autoplay: bool,
    /// Each VFO's TS as auto play last saw it.
    lock_seen: BTreeMap<VfoId, LockSeen>,
    /// BISS keys kept by carrier, and given back.
    biss: biss_memory::BissMemory,
    radar_scope: radar_scope::RadarScope,
    /// The transmit panel (DVB-S2/S2X from a TS, to the HackRF or a file).
    tx: transmit::TxPanel,
    /// A player to open on a multicast audio stream once it is relayed.
    pending_audio: Option<(
        VfoId,
        std::net::SocketAddr,
        player::Player,
        std::time::Instant,
    )>,
    /// A player to open once its VFO's TCP server is up.
    pending_player: Option<(VfoId, player::Player, std::time::Instant)>,
    note: String,
    overview: sweep_overview::Overview,
    streamreader: streamreader_panel::Panel,
    toolbar_saved_at: std::time::Instant,
    automation: automation::Automation,
    #[cfg(feature = "hackrf")]
    radio: radio::RadioPanel,
    /// Live controls while a radio (HackRF or Fobos) is the source.
    #[cfg(feature = "hackrf")]
    live: Option<radio::Live>,
    #[cfg(all(windows, feature = "uhd"))]
    uhd_settings: decsat_io::UhdSettings,
    #[cfg(all(windows, feature = "uhd"))]
    uhd_open: bool,
    #[cfg(all(windows, feature = "uhd"))]
    uhd_selected: bool,
    #[cfg(all(windows, feature = "uhd"))]
    uhd_running: bool,
    #[cfg(all(windows, feature = "uhd"))]
    uhd_control: Option<decsat_io::UhdControl>,
    #[cfg(feature = "pluto")]
    pluto_settings: pluto_panel::PlutoUi,
    #[cfg(feature = "pluto")]
    pluto_open: bool,
    #[cfg(feature = "pluto")]
    pluto_selected: bool,
    #[cfg(feature = "pluto")]
    pluto_running: bool,
    #[cfg(feature = "pluto")]
    pluto_control: Option<decsat_io::PlutoControl>,
    #[cfg(all(windows, feature = "rtl"))]
    rtl_settings: decsat_io::RtlSettings,
    #[cfg(all(windows, feature = "rtl"))]
    rtl_open: bool,
    #[cfg(all(windows, feature = "rtl"))]
    rtl_selected: bool,
    #[cfg(all(windows, feature = "rtl"))]
    rtl_running: bool,
    #[cfg(all(windows, feature = "rtl"))]
    rtl_control: Option<decsat_io::RtlControl>,
    /// Network IQ (SDR++'s IQ Exporter, GNU Radio, rtl_tcp): where from, as
    /// a `tcp://`, `listen://` or `udp://` URL, the stream's settings (its
    /// centre is the IF the sender is tuned to) and the LNB's LO above it.
    net_url: String,
    net_settings: decsat_io::NetIqSettings,
    net_lo_hz: f64,
    net_open: bool,
    /// Switch Network IQ to the rate that arrives when it is off by more
    /// than 1.5 % (saved as `device.net.auto_rate`).
    net_auto_rate: bool,
    /// Rate switches made automatically since the user last started the
    /// stream: capped, so a sender that keeps stalling cannot loop it.
    net_auto_switches: u8,
    net_selected: bool,
    net_running: bool,
    /// A live radio's rate is divided by this before the engine (1 = none):
    /// one setting for every receiver, see `decimation`.
    decimation: u32,
    net_control: Option<decsat_io::NetIqControl>,
    /// An SDR++ server as the receiver.
    sdrpp: sdrpp_panel::SdrppUi,
    /// A DecSAT server as the source, and this app as one.
    remote: remote_panel::RemotePanel,
    /// The radio's tuning the VFOs were last placed against (`None` until
    /// the first frame), to carry them along when it changes.
    #[cfg(feature = "hackrf")]
    tuned_hz: Option<u64>,
    /// Keep the session (radio, source, VFOs) for next time; what was last
    /// written, and when it was last looked at.
    remember: bool,
    session_saved: String,
    session_at: std::time::Instant,
    /// The frequency plan (named carriers), if one is loaded.
    plan: Vec<freqplan::Bookmark>,
    /// The LNB's error, Hz: added to the RF scale (axis, plan, readout) so
    /// the carriers line up with their plan frequencies; the radio's tuning
    /// is unchanged. Kept aligned with the plan every few seconds when
    /// `plan_keep`.
    lo_trim_hz: f64,
    /// The LNB's LO is above the band (C band, 5150 MHz): RF = LO − tuned,
    /// and the source turns the mirrored band back over.
    lo_high_side: bool,
    /// The LO dropdown shows its Custom box (also shown for an LO that is
    /// not in the list).
    lo_custom: bool,
    /// Turn a file's spectrum over (a recording made behind such an LNB).
    flip_file: bool,
    /// The flag the running source reads: see `decsat_io::Mirror`.
    mirror: std::sync::Arc<std::sync::atomic::AtomicBool>,
    plan_keep: bool,
    plan_keep_at: std::time::Instant,
    /// The voice floor's hold, kept while it is off.
    voice_hold_s: f32,
    /// The sound outputs there are, read when the device list is opened
    /// (listing them is slow on Windows), and when.
    audio_devices: Vec<String>,
    audio_devices_at: Option<std::time::Instant>,
}

impl Default for App {
    fn default() -> Self {
        App {
            engine: None,
            path: None,
            sample_rate: 2e6,
            format: SampleFormat::Cs8,
            rf_center_mhz: 0.0,
            opts: EngineOptions::default(),
            applied: None,
            history: History::default(),
            ring: RingImage::default(),
            fine: Default::default(),
            last_seq: 0,
            row_pacer: Default::default(),
            front: FrontStatus::default(),
            band: BandView::default(),
            vfos: Vec::new(),
            statuses: BTreeMap::new(),
            carrier_caps: carrier_caps::CarrierCaps::load(&prefs::satellite()),
            satellite: prefs::satellite(),
            snapshot: snapshot::Snapshot::default(),
            log: session_log::SessionLog::default(),
            orbit_found: Vec::new(),
            satellites: prefs::satellites(),
            unnamed_kept: prefs::unnamed_kept(),
            satellite_edit: String::new(),
            survey: Default::default(),
            about: false,
            beacon_window: beacon_list::BeaconWindow::new(),
            beacon_marks: prefs::beacon_marks(),
            beacon_marks_before: String::new(),
            beacon_scene: Default::default(),
            auto_pick: Default::default(),
            tone: Default::default(),
            selected: None,
            new_decoder: DecoderKind::Identify,
            names: 1,
            paused: false,
            pending_player: None,
            pending_audio: None,
            ts_viewer: Default::default(),
            dns_viewer: Default::default(),
            tv: Default::default(),
            tv_autoplay: prefs::tv_autoplay(),
            lock_seen: BTreeMap::new(),
            biss: Default::default(),
            radar_scope: Default::default(),
            tx: Default::default(),
            note: String::new(),
            overview: {
                let mut o = sweep_overview::Overview::default();
                let settings = prefs::toolbar_settings();
                let get = |key: &str| {
                    settings
                        .iter()
                        .find(|(k, _)| k == key)
                        .map(|(_, v)| v.as_str())
                };
                o.visible = get("toolbar.overview.visible") == Some("1");
                o.scope = get("toolbar.overview.scope")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                o.custom_lo = get("toolbar.overview.lo")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(o.custom_lo);
                o.custom_hi = get("toolbar.overview.hi")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(o.custom_hi);
                o
            },
            streamreader: Default::default(),
            toolbar_saved_at: std::time::Instant::now(),
            automation: automation::Automation::new(&automation::Options::default()),
            #[cfg(feature = "hackrf")]
            radio: radio::RadioPanel::default(),
            #[cfg(feature = "hackrf")]
            live: None,
            #[cfg(all(windows, feature = "uhd"))]
            uhd_settings: decsat_io::UhdSettings::default(),
            #[cfg(all(windows, feature = "uhd"))]
            uhd_open: false,
            #[cfg(all(windows, feature = "uhd"))]
            uhd_selected: false,
            #[cfg(all(windows, feature = "uhd"))]
            uhd_running: false,
            #[cfg(all(windows, feature = "uhd"))]
            uhd_control: None,
            #[cfg(feature = "pluto")]
            pluto_settings: pluto_panel::PlutoUi::default(),
            #[cfg(feature = "pluto")]
            pluto_open: false,
            #[cfg(feature = "pluto")]
            pluto_selected: false,
            #[cfg(feature = "pluto")]
            pluto_running: false,
            #[cfg(feature = "pluto")]
            pluto_control: None,
            #[cfg(all(windows, feature = "rtl"))]
            rtl_settings: decsat_io::RtlSettings::default(),
            #[cfg(all(windows, feature = "rtl"))]
            rtl_open: false,
            #[cfg(all(windows, feature = "rtl"))]
            rtl_selected: false,
            #[cfg(all(windows, feature = "rtl"))]
            rtl_running: false,
            #[cfg(all(windows, feature = "rtl"))]
            rtl_control: None,
            net_url: "tcp://127.0.0.1:7777".into(),
            net_settings: decsat_io::NetIqSettings {
                sample_rate: 8e6,
                center_hz: 1_100e6,
                ..decsat_io::NetIqSettings::default()
            },
            net_lo_hz: 0.0,
            net_open: false,
            net_auto_rate: true,
            net_auto_switches: 0,
            net_selected: false,
            net_running: false,
            decimation: 1,
            net_control: None,
            sdrpp: sdrpp_panel::SdrppUi::default(),
            remote: Default::default(),
            #[cfg(feature = "hackrf")]
            tuned_hz: None,
            remember: false,
            session_saved: String::new(),
            session_at: std::time::Instant::now(),
            plan: Vec::new(),
            lo_trim_hz: 0.0,
            lo_high_side: false,
            lo_custom: false,
            flip_file: false,
            mirror: Default::default(),
            plan_keep: false,
            plan_keep_at: std::time::Instant::now(),
            voice_hold_s: decsat_engine::floor::hold().unwrap_or(3.0),
            audio_devices: Vec::new(),
            audio_devices_at: None,
        }
    }
}

/// How the satellite choice shows the plan and labels kept before
/// satellites were named.
const UNNAMED_SATELLITE: &str = "(unnamed)";

impl App {
    fn next_name(&self) -> String {
        format!("VFO {}", self.names)
    }

    /// Load the frequency plan in `path` (an SDR++ bookmark list).
    fn load_plan(&mut self, path: &std::path::Path) {
        match freqplan::load(path) {
            Ok(plan) => {
                self.note = format!(
                    "Frequency plan: {} carriers from {}",
                    plan.len(),
                    path.file_name().unwrap_or_default().to_string_lossy()
                );
                self.plan = plan;
            }
            Err(e) => self.note = format!("Frequency plan not read: {e}"),
        }
    }

    /// The session to remember: the HackRF panel, the file source's
    /// settings and the VFOs (see `session`).
    fn session_pairs(&self) -> Vec<(String, String)> {
        let mut p = vec![
            ("radio.lo_trim_hz".to_string(), self.lo_trim_hz.to_string()),
            (
                "radio.lo_high_side".to_string(),
                (self.lo_high_side as u8).to_string(),
            ),
            (
                "radio.plan_keep".to_string(),
                u8::from(self.plan_keep).to_string(),
            ),
            ("source.rate".to_string(), self.sample_rate.to_string()),
            ("radio.decimation".to_string(), self.decimation.to_string()),
            (
                "source.format".to_string(),
                session::format_name(self.format).to_string(),
            ),
            (
                "source.rf_center_mhz".to_string(),
                self.rf_center_mhz.to_string(),
            ),
        ];
        #[cfg(feature = "hackrf")]
        {
            let r = &self.radio;
            p.extend([
                (
                    "radio.center_hz".to_string(),
                    r.settings.center_hz.to_string(),
                ),
                ("radio.rate".to_string(), r.settings.sample_rate.to_string()),
                (
                    "radio.lna_db".to_string(),
                    r.settings.gains.lna_db.to_string(),
                ),
                (
                    "radio.vga_db".to_string(),
                    r.settings.gains.vga_db.to_string(),
                ),
                (
                    "radio.amp".to_string(),
                    u8::from(r.settings.gains.amp).to_string(),
                ),
                ("radio.lnb_lo_mhz".to_string(), r.lnb_lo_mhz.to_string()),
                ("radio.device".to_string(), r.device.key().to_string()),
            ]);
            #[cfg(feature = "fobos")]
            p.extend([
                ("fobos.rate".to_string(), r.fobos.sample_rate.to_string()),
                ("fobos.lna".to_string(), r.fobos.gains.lna.to_string()),
                ("fobos.vga".to_string(), r.fobos.gains.vga.to_string()),
                (
                    "fobos.ext_clock".to_string(),
                    u8::from(r.fobos.external_clock).to_string(),
                ),
            ]);
            #[cfg(feature = "airspy")]
            p.extend([
                ("airspy.rate".to_string(), r.airspy.sample_rate.to_string()),
                ("airspy.gain".to_string(), r.airspy.gains.step.to_string()),
                (
                    "airspy.mode".to_string(),
                    match r.airspy.gains.mode {
                        decsat_io::AirspyGainMode::Linearity => "linearity",
                        decsat_io::AirspyGainMode::Sensitivity => "sensitivity",
                    }
                    .to_string(),
                ),
            ]);
            #[cfg(feature = "sdrplay")]
            p.extend([
                (
                    "sdrplay.rate".to_string(),
                    r.sdrplay.sample_rate.to_string(),
                ),
                ("sdrplay.lna".to_string(), r.sdrplay.gains.lna.to_string()),
                ("sdrplay.gr".to_string(), r.sdrplay.gains.gr.to_string()),
                (
                    "sdrplay.tuner_b".to_string(),
                    u8::from(r.sdrplay.tuner_b).to_string(),
                ),
            ]);
        }
        // Persist the active hardware and all device-specific control-panel values.
        // Only reassigned by the Windows-only radio backends below.
        #[allow(unused_mut)]
        let mut active = "hackrf";
        #[cfg(all(windows, feature = "uhd"))]
        if self.uhd_selected {
            active = "uhd";
        }
        #[cfg(feature = "pluto")]
        if self.pluto_selected {
            active = "pluto";
        }
        #[cfg(all(windows, feature = "rtl"))]
        if self.rtl_selected {
            active = "rtl";
        }
        if self.net_selected {
            active = "net";
        }
        if self.sdrpp.selected {
            active = "sdrpp";
        }
        if self.remote.selected {
            active = "remote";
        }
        for (k, v) in [
            ("addr", self.sdrpp.addr.clone()),
            ("iq", self.sdrpp.sample.label().into()),
            (
                "zstd",
                if self.sdrpp.compression { "1" } else { "0" }.into(),
            ),
            ("center", self.sdrpp.center_hz.to_string()),
            ("lo", self.sdrpp.lo_hz.to_string()),
        ] {
            p.push((format!("device.sdrpp.{k}"), v));
        }
        p.push(("device.selected".into(), active.into()));
        for (k, v) in [
            ("addr", self.remote.addr.clone()),
            ("radio", self.remote.radio_key.clone()),
            ("center", self.remote.center_hz.to_string()),
            ("rate", self.remote.rate.to_string()),
            ("lo", self.remote.lo_hz.to_string()),
            ("smart", if self.remote.smart { "1" } else { "0" }.into()),
            ("bits", self.remote.bits.to_string()),
        ] {
            p.push((format!("device.remote.{k}"), v));
        }
        {
            let u = &self.net_settings;
            for (k, v) in [
                ("url", self.net_url.clone()),
                ("iq", u.sample.label().into()),
                ("rate", u.sample_rate.to_string()),
                ("center", u.center_hz.to_string()),
                ("lo", self.net_lo_hz.to_string()),
                (
                    "auto_rate",
                    if self.net_auto_rate { "1" } else { "0" }.into(),
                ),
            ] {
                p.push((format!("device.net.{k}"), v));
            }
        }
        #[cfg(all(windows, feature = "uhd"))]
        {
            let u = &self.uhd_settings;
            for (k, v) in [
                ("args", u.device_args.clone()),
                ("center", u.center_hz.to_string()),
                ("rate", u.rate.to_string()),
                ("gain", u.gain.to_string()),
                ("channel", u.channel.to_string()),
                ("antenna", u.antenna.clone()),
                ("bandwidth", u.bandwidth.to_string()),
                ("lo", u.lnb_lo_hz.to_string()),
            ] {
                p.push((format!("device.uhd.{k}"), v));
            }
        }
        #[cfg(feature = "pluto")]
        {
            let u = &self.pluto_settings;
            for (k, v) in [
                ("uri", u.uri.clone()),
                ("center", u.center_hz.to_string()),
                ("rate", u.rate.to_string()),
                ("gain", u.gain.to_string()),
                ("agc", u.agc.to_string()),
                ("eightbit", u.eight_bit.to_string()),
                ("bandwidth", u.bandwidth.to_string()),
                ("lo", u.lnb_lo_hz.to_string()),
            ] {
                p.push((format!("device.pluto.{k}"), v));
            }
        }
        #[cfg(all(windows, feature = "rtl"))]
        {
            let u = &self.rtl_settings;
            for (k, v) in [
                ("index", u.device_index.to_string()),
                ("center", u.center_hz.to_string()),
                ("rate", u.rate.to_string()),
                ("gain", u.gain_tenths.to_string()),
                ("manual", u.manual_gain.to_string()),
                ("lo", u.lnb_lo_hz.to_string()),
            ] {
                p.push((format!("device.rtl.{k}"), v));
            }
        }
        let surveying = self.survey.vfo_ids();
        let kept = self.vfos.iter().filter(|v| !surveying.contains(&v.id));
        for (i, v) in kept.enumerate() {
            p.push((format!("vfo.{i}"), session::vfo_text(&v.settings)));
        }
        p
    }

    /// What the survey asks: its VFOs made, changed and removed (made without
    /// taking the selection), and a VFO kept on a result.
    fn apply_survey(&mut self, reqs: Vec<survey::Request>) {
        for r in reqs {
            match r {
                survey::Request::Create(i, s) => {
                    let (sel, before) = (self.selected, self.vfos.len());
                    self.apply(Action::Create(s));
                    let id = (self.vfos.len() > before)
                        .then(|| self.vfos.last().map(|v| v.id))
                        .flatten();
                    self.selected = sel;
                    self.survey.created(i, id);
                }
                survey::Request::Update(id, s) => self.apply(Action::Update(id, s)),
                survey::Request::Remove(id) => self.apply(Action::Remove(id)),
                survey::Request::Keep(s) => self.apply(Action::Create(s)),
                survey::Request::ResetLabels => self.reset_labels(),
            }
        }
    }

    /// The dish is on satellite `name` now ("" for none named): its own plan
    /// and carrier labels take the place of the last one's.
    fn choose_satellite(&mut self, name: &str) {
        let _ = prefs::set_satellite(name);
        self.satellite = name.to_string();
        self.satellites = prefs::satellites();
        self.unnamed_kept = prefs::unnamed_kept();
        self.carrier_caps = carrier_caps::CarrierCaps::load(name);
        self.survey.found.clear();
        self.plan.clear();
        if let Some(p) = prefs::freqplan_path(name) {
            self.load_plan(&p);
        }
        self.note = format!(
            "Satellite {}: {} plan carriers, {} carriers labelled",
            if name.is_empty() {
                UNNAMED_SATELLITE
            } else {
                name
            },
            self.plan.len(),
            self.carrier_caps.count()
        );
    }

    /// Name the satellite chosen `name` (the one from before satellites
    /// were named, or a misspelt one): its plan and labels keep with it.
    fn rename_satellite(&mut self, name: &str) {
        let _ = prefs::rename_satellite(&self.satellite, name);
        self.satellite = name.to_string();
        self.satellites = prefs::satellites();
        self.unnamed_kept = prefs::unnamed_kept();
        self.carrier_caps = carrier_caps::CarrierCaps::load(name);
        self.note = format!("This satellite is {name} now");
    }

    /// The toolbar's satellite choice: each satellite keeps its own plan
    /// and carrier labels, shown only while it is chosen. Satellites are
    /// added and renamed in its list.
    fn satellite_choice(&mut self, ui: &mut egui::Ui) {
        let shown = if self.satellite.is_empty() {
            UNNAMED_SATELLITE.to_string()
        } else {
            self.satellite.clone()
        };
        let mut chosen: Option<String> = None;
        let mut renamed: Option<String> = None;
        // A satellite the carriers name that is not the one chosen: said
        // beside the list, offered first in it.
        let hint = self
            .orbit_found
            .iter()
            .find(|f| {
                let n = orbit::at(f.deg).map_or(String::new(), |s| s.name.clone());
                n.is_empty() || !self.satellite.contains(&n)
            })
            .cloned();
        egui::ComboBox::from_id_salt("satellite")
            .width(110.0)
            .truncate()
            .selected_text(shown)
            // Typing a new name is a click inside: only one outside closes.
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show_ui(ui, |ui| {
                // The satellites the carriers say they are on.
                if !self.orbit_found.is_empty() {
                    ui.label(egui::RichText::new("Signalled by the carriers").weak());
                    for f in &self.orbit_found {
                        let name = orbit::satellite_name(f.deg);
                        let existing = self
                            .satellites
                            .iter()
                            .find(|s| prefs::satellite_name_ok(&name, &[(*s).clone()]).is_none())
                            .cloned();
                        if ui
                            .selectable_label(
                                existing.as_deref() == Some(self.satellite.as_str()),
                                format!("📡 {}", orbit::label(f.deg)),
                            )
                            .on_hover_text(format!(
                                "{}: choose (or add) \"{}\"",
                                f.source,
                                existing.as_deref().unwrap_or(&name)
                            ))
                            .clicked()
                        {
                            chosen = Some(existing.unwrap_or(name));
                        }
                    }
                    ui.separator();
                }
                // The labels from before satellites were named, while kept.
                if (self.satellite.is_empty() || self.unnamed_kept)
                    && ui
                        .selectable_label(self.satellite.is_empty(), UNNAMED_SATELLITE)
                        .on_hover_text(
                            "The plan and carrier labels kept before satellites were named: \
                             choose it, then name it below",
                        )
                        .clicked()
                {
                    chosen = Some(String::new());
                }
                for sat in &self.satellites {
                    if ui
                        .selectable_label(*sat == self.satellite, sat.as_str())
                        .clicked()
                    {
                        chosen = Some(sat.clone());
                    }
                }
                ui.separator();
                let ok = prefs::satellite_name_ok(&self.satellite_edit, &self.satellites);
                ui.add(
                    egui::TextEdit::singleline(&mut self.satellite_edit)
                        .hint_text("name, e.g. Intelsat 19")
                        .desired_width(150.0),
                );
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(ok.is_some(), egui::Button::new("Add"))
                        .on_hover_text("A new satellite, chosen: no plan or labels yet")
                        .clicked()
                    {
                        chosen = ok.clone();
                    }
                    if ui
                        .add_enabled(ok.is_some(), egui::Button::new("Rename this one"))
                        .on_hover_text(
                            "Give the satellite chosen this name: its plan and carrier labels \
                             go with it",
                        )
                        .clicked()
                    {
                        renamed = ok.clone();
                    }
                });
                if chosen.is_some() || renamed.is_some() {
                    ui.close();
                }
            })
            .response
            .on_hover_text(
                "The satellite the dish is on. Each keeps its own frequency plan and carrier \
                 labels, shown only while it is chosen: another satellite's names at the same \
                 frequencies would be wrong.",
            );
        if let Some(f) = hint {
            ui.label(
                egui::RichText::new(format!("📡 {}?", orbit::label(f.deg)))
                    .color(egui::Color32::from_rgb(255, 196, 80)),
            )
            .on_hover_text(format!(
                "{} says the carrier is on {} — the satellite list offers it by name. The \
                 satellite chosen keeps the plan and carrier labels.",
                f.source,
                orbit::label(f.deg)
            ));
        }
        if let Some(name) = renamed {
            self.satellite_edit.clear();
            self.rename_satellite(&name);
        } else if let Some(name) = chosen {
            self.satellite_edit.clear();
            self.choose_satellite(&name);
        }
    }

    /// Every carrier label on the waterfall gone (what is known of the
    /// carriers, kept between runs), and the survey's results with them.
    fn reset_labels(&mut self) {
        let n = self.carrier_caps.forget_all();
        self.survey.found.clear();
        self.note = format!("Labels reset: {n} carriers forgotten.");
        self.survey.note = Some(self.note.clone());
    }

    /// Take back the session saved last time. The VFOs wait in the list for
    /// the first source to start (`start_engine` adds them).
    fn restore_session(&mut self) {
        let saved = prefs::session();
        let get = |key: &str| {
            saved
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.as_str())
        };
        if let Some(v) = get("radio.lo_trim_hz").and_then(|v| v.parse().ok()) {
            self.lo_trim_hz = v;
        }
        self.lo_high_side = get("radio.lo_high_side") == Some("1");
        self.plan_keep = get("radio.plan_keep") == Some("1");
        if let Some(v) = get("source.rate").and_then(|v| v.parse().ok()) {
            self.sample_rate = v;
        }
        if let Some(v) = get("radio.decimation").and_then(|v| v.parse().ok()) {
            self.decimation = decsat_io::snap_decimation(v);
        }
        if let Some(f) = get("source.format").and_then(session::format_by_name) {
            self.format = f;
        }
        if let Some(v) = get("source.rf_center_mhz").and_then(|v| v.parse().ok()) {
            self.rf_center_mhz = v;
        }
        #[cfg(feature = "hackrf")]
        {
            let r = &mut self.radio;
            if let Some(v) = get("radio.center_hz").and_then(|v| v.parse().ok()) {
                r.settings.center_hz = v;
            }
            if let Some(v) = get("radio.rate").and_then(|v| v.parse().ok()) {
                r.settings.sample_rate = v;
            }
            if let Some(v) = get("radio.lna_db").and_then(|v| v.parse().ok()) {
                r.settings.gains.lna_db = v;
            }
            if let Some(v) = get("radio.vga_db").and_then(|v| v.parse().ok()) {
                r.settings.gains.vga_db = v;
            }
            if let Some(v) = get("radio.amp") {
                r.settings.gains.amp = v == "1";
            }
            if let Some(v) = get("radio.lnb_lo_mhz").and_then(|v| v.parse().ok()) {
                r.lnb_lo_mhz = v;
            }
            if let Some(d) = get("radio.device").and_then(radio::Device::from_key) {
                r.device = d;
            }
            #[cfg(feature = "fobos")]
            {
                if let Some(v) = get("fobos.rate").and_then(|v| v.parse().ok()) {
                    r.fobos.sample_rate = v;
                }
                if let Some(v) = get("fobos.lna").and_then(|v| v.parse().ok()) {
                    r.fobos.gains.lna = v;
                }
                if let Some(v) = get("fobos.vga").and_then(|v| v.parse().ok()) {
                    r.fobos.gains.vga = v;
                }
                if let Some(v) = get("fobos.ext_clock") {
                    r.fobos.external_clock = v == "1";
                }
                r.fobos.gains = r.fobos.gains.snapped();
            }
            #[cfg(feature = "airspy")]
            {
                if let Some(v) = get("airspy.rate").and_then(|v| v.parse().ok()) {
                    r.airspy.sample_rate = v;
                }
                if let Some(v) = get("airspy.gain").and_then(|v| v.parse().ok()) {
                    r.airspy.gains.step = v;
                }
                if let Some(v) = get("airspy.mode") {
                    r.airspy.gains.mode = if v == "sensitivity" {
                        decsat_io::AirspyGainMode::Sensitivity
                    } else {
                        decsat_io::AirspyGainMode::Linearity
                    };
                }
                r.airspy.gains = r.airspy.gains.snapped();
            }
            #[cfg(feature = "sdrplay")]
            {
                if let Some(v) = get("sdrplay.rate").and_then(|v| v.parse().ok()) {
                    r.sdrplay.sample_rate = v;
                }
                if let Some(v) = get("sdrplay.lna").and_then(|v| v.parse().ok()) {
                    r.sdrplay.gains.lna = v;
                }
                if let Some(v) = get("sdrplay.gr").and_then(|v| v.parse().ok()) {
                    r.sdrplay.gains.gr = v;
                }
                if let Some(v) = get("sdrplay.tuner_b") {
                    r.sdrplay.tuner_b = v == "1";
                }
                r.sdrplay.gains = r.sdrplay.gains.snapped();
            }
        }
        // Restore source preference without opening USB hardware automatically.
        // The next Start uses the selected source and the saved settings.
        #[cfg(all(windows, feature = "uhd"))]
        {
            let u = &mut self.uhd_settings;
            if let Some(v) = get("device.uhd.args") {
                u.device_args = v.into();
            }
            if let Some(v) = get("device.uhd.center").and_then(|s| s.parse().ok()) {
                u.center_hz = v;
            }
            if let Some(v) = get("device.uhd.rate").and_then(|s| s.parse().ok()) {
                u.rate = v;
            }
            if let Some(v) = get("device.uhd.gain").and_then(|s| s.parse().ok()) {
                u.gain = v;
            }
            if let Some(v) = get("device.uhd.channel").and_then(|s| s.parse().ok()) {
                u.channel = v;
            }
            if let Some(v) = get("device.uhd.antenna") {
                u.antenna = v.into();
            }
            if let Some(v) = get("device.uhd.bandwidth").and_then(|s| s.parse().ok()) {
                u.bandwidth = v;
            }
            if let Some(v) = get("device.uhd.lo").and_then(|s| s.parse().ok()) {
                u.lnb_lo_hz = v;
            }
        }
        #[cfg(feature = "pluto")]
        {
            let u = &mut self.pluto_settings;
            if let Some(v) = get("device.pluto.uri") {
                u.uri = v.into();
            }
            if let Some(v) = get("device.pluto.center").and_then(|s| s.parse().ok()) {
                u.center_hz = v;
            }
            if let Some(v) = get("device.pluto.rate").and_then(|s| s.parse().ok()) {
                u.rate = v;
            }
            if let Some(v) = get("device.pluto.gain").and_then(|s| s.parse().ok()) {
                u.gain = v;
            }
            if let Some(v) = get("device.pluto.agc").and_then(|s| s.parse().ok()) {
                u.agc = v;
            }
            if let Some(v) = get("device.pluto.eightbit").and_then(|s| s.parse().ok()) {
                u.eight_bit = v;
            }
            if let Some(v) = get("device.pluto.bandwidth").and_then(|s| s.parse().ok()) {
                u.bandwidth = v;
            }
            if let Some(v) = get("device.pluto.lo").and_then(|s| s.parse().ok()) {
                u.lnb_lo_hz = v;
            }
        }
        #[cfg(all(windows, feature = "rtl"))]
        {
            let u = &mut self.rtl_settings;
            if let Some(v) = get("device.rtl.index").and_then(|s| s.parse().ok()) {
                u.device_index = v;
            }
            if let Some(v) = get("device.rtl.center").and_then(|s| s.parse().ok()) {
                u.center_hz = v;
            }
            if let Some(v) = get("device.rtl.rate").and_then(|s| s.parse().ok()) {
                u.rate = v;
            }
            if let Some(v) = get("device.rtl.gain").and_then(|s| s.parse().ok()) {
                u.gain_tenths = v;
            }
            if let Some(v) = get("device.rtl.manual").and_then(|s| s.parse().ok()) {
                u.manual_gain = v;
            }
            if let Some(v) = get("device.rtl.lo").and_then(|s| s.parse().ok()) {
                u.lnb_lo_hz = v;
            }
        }
        if let Some(v) = get("device.net.url") {
            self.net_url = v.to_string();
        }
        if let Some(v) = get("device.net.iq").and_then(decsat_io::NetSample::parse) {
            self.net_settings.sample = v;
        }
        if let Some(v) = get("device.net.rate").and_then(|s| s.parse().ok()) {
            self.net_settings.sample_rate = v;
        }
        if let Some(v) = get("device.net.center").and_then(|s| s.parse().ok()) {
            self.net_settings.center_hz = v;
        }
        if let Some(v) = get("device.net.lo").and_then(|s| s.parse().ok()) {
            self.net_lo_hz = v;
        }
        if let Some(v) = get("device.net.auto_rate") {
            self.net_auto_rate = v != "0";
        }
        if let Some(v) = get("device.remote.addr") {
            self.remote.addr = v.to_string();
        }
        if let Some(v) = get("device.remote.radio") {
            self.remote.radio_key = v.to_string();
        }
        if let Some(v) = get("device.remote.center").and_then(|s| s.parse().ok()) {
            self.remote.center_hz = v;
        }
        if let Some(v) = get("device.remote.rate").and_then(|s| s.parse().ok()) {
            self.remote.rate = v;
        }
        if let Some(v) = get("device.remote.lo").and_then(|s| s.parse().ok()) {
            self.remote.lo_hz = v;
        }
        if let Some(v) = get("device.remote.smart") {
            self.remote.smart = v == "1";
        }
        if let Some(v) = get("device.remote.bits").and_then(|s| s.parse().ok()) {
            self.remote.bits = v;
        }
        if let Some(v) = get("device.sdrpp.addr") {
            self.sdrpp.addr = v.to_string();
        }
        if let Some(v) = get("device.sdrpp.iq").and_then(decsat_io::SdrppSample::parse) {
            self.sdrpp.sample = v;
        }
        if let Some(v) = get("device.sdrpp.zstd") {
            self.sdrpp.compression = v == "1";
        }
        if let Some(v) = get("device.sdrpp.center").and_then(|s| s.parse().ok()) {
            self.sdrpp.center_hz = v;
        }
        if let Some(v) = get("device.sdrpp.lo").and_then(|s| s.parse().ok()) {
            self.sdrpp.lo_hz = v;
        }
        match get("device.selected") {
            Some("remote") => self.remote.selected = true,
            Some("sdrpp") => self.sdrpp.selected = true,
            Some("net") => self.net_selected = true,
            #[cfg(all(windows, feature = "uhd"))]
            Some("uhd") => self.uhd_selected = true,
            #[cfg(feature = "pluto")]
            Some("pluto") => self.pluto_selected = true,
            #[cfg(all(windows, feature = "rtl"))]
            Some("rtl") => self.rtl_selected = true,
            _ => {}
        }
        let dir = prefs::output_dir();
        for i in 0.. {
            let Some(line) = get(&format!("vfo.{i}")) else {
                break;
            };
            if let Some(s) = session::vfo_from_text(line, dir.clone()) {
                self.vfos.push(UiVfo {
                    id: i + 1,
                    settings: s,
                });
            }
        }
        self.names = self.vfos.len() as u32 + 1;
        self.session_saved = format!("{:?}", self.session_pairs());
    }

    /// Write the session when it has changed (looked at every 2 s).
    fn keep_session(&mut self) {
        if !self.remember || self.session_at.elapsed() < std::time::Duration::from_secs(2) {
            return;
        }
        self.session_at = std::time::Instant::now();
        let pairs = self.session_pairs();
        let text = format!("{pairs:?}");
        if text != self.session_saved && prefs::save_session(&pairs).is_ok() {
            self.session_saved = text;
        }
    }

    /// Whether the LNB's LO is taken as above the band (RF = LO − tuned).
    /// Not when the server decodes: its engine has the samples, unmirrored.
    fn high_side(&self) -> bool {
        self.lo_high_side && !matches!(self.engine, Some(remote_panel::AnyEngine::Remote(_)))
    }

    /// RF for a tuner frequency through an LO, Hz, on the chosen side.
    fn mix(&self, lo: f64, tuned: f64) -> f64 {
        lnb::rf(lo, tuned, self.high_side())
    }

    /// Tuner frequency for an RF through an LO, Hz, on the chosen side.
    fn unmix(&self, lo: f64, rf: f64) -> f64 {
        lnb::tuned(lo, rf, self.high_side())
    }

    /// Whether the source's spectrum is being turned over: a file ticked
    /// Flip, or a radio behind a high-side LNB.
    fn mirrored(&self) -> bool {
        if self.path.is_some() {
            self.flip_file
        } else {
            self.high_side() && self.overview_lo() > 0.0
        }
    }

    /// −1 while mirrored, +1 otherwise: the way a carrier moves across the
    /// span when the tuner moves up.
    fn mirror_sign(&self) -> f64 {
        if self.mirrored() { -1.0 } else { 1.0 }
    }

    /// Tell the running source which way round to deliver the band.
    fn sync_mirror(&mut self) {
        let on = self.mirrored();
        self.mirror.store(on, std::sync::atomic::Ordering::Relaxed);
        #[cfg(feature = "hackrf")]
        {
            self.radio.lo_high_side = self.high_side();
        }
    }

    /// RF frequency at the span's centre. With no file open this is the
    /// radio's tuning (plus LO), whether or not it is running yet.
    fn rf_center(&self) -> f64 {
        let rf = self.rf_untrimmed();
        if rf > 0.0 { rf + self.lo_trim_hz } else { rf }
    }

    /// The span's RF centre as the radio's tuning and LO (or the file's
    /// centre) give it, before the LO trim.
    fn rf_untrimmed(&self) -> f64 {
        if self.path.is_none() && self.remote.selected {
            return self.mix(self.remote.lo_hz, self.remote.center_hz);
        }
        #[cfg(all(windows, feature = "uhd"))]
        if self.path.is_none() && self.uhd_selected {
            return self.mix(self.uhd_settings.lnb_lo_hz, self.uhd_settings.center_hz);
        }
        #[cfg(feature = "pluto")]
        if self.path.is_none() && self.pluto_selected {
            return self.mix(self.pluto_settings.lnb_lo_hz, self.pluto_settings.center_hz);
        }
        #[cfg(all(windows, feature = "rtl"))]
        if self.path.is_none() && self.rtl_selected {
            return self.mix(
                self.rtl_settings.lnb_lo_hz,
                self.rtl_settings.center_hz as f64,
            );
        }
        if self.path.is_none() && self.net_selected {
            return self.mix(self.net_lo_hz, self.net_settings.center_hz);
        }
        if self.path.is_none() && self.sdrpp.selected {
            return self.mix(self.sdrpp.lo_hz, self.sdrpp.center_hz);
        }
        #[cfg(feature = "hackrf")]
        if self.path.is_none() {
            return self.radio.rf_center();
        }
        self.rf_center_mhz * 1e6
    }

    /// Whether the span could hold the HackRF's own artefacts (Bluetooth in its
    /// IF): a HackRF chosen as the radio, or a file (which may be from one).
    fn source_is_hackrf(&self) -> bool {
        #[cfg(feature = "hackrf")]
        if self.path.is_none() {
            return self.radio.device == radio::Device::HackRf;
        }
        true
    }

    /// What a HackRF would be tuned to for this span (no LO): the radio's
    /// tuning, or a file's centre as its name gives it (`decsat record`
    /// names its files by the tuning).
    fn hackrf_tuning(&self) -> f64 {
        #[cfg(feature = "hackrf")]
        if self.path.is_none() {
            return self.front.center_freq;
        }
        self.rf_center_mhz * 1e6
    }

    /// Set the LO trim so the detected carriers line up with the plan: a
    /// search of ±3 MHz, or (`keep`) a small step from where it is.
    fn align_to_plan(&mut self, keep: bool) {
        let raw = self.rf_untrimmed();
        if raw <= 0.0 || self.plan.is_empty() {
            if !keep {
                self.note =
                    "Aligning needs a plan and the RF centre (tuning + LO, or the file's)".into();
            }
            return;
        }
        let seen: Vec<(f64, f64)> = self
            .front
            .carriers
            .iter()
            .filter(|c| !c.narrow)
            .map(|c| (raw + c.center_hz, c.bandwidth_hz))
            .collect();
        // Two bins of the spectrum: how well a carrier's centre is known.
        let tol = (2.0 * self.sample_rate / 4096.0).max(1_000.0);
        let search = if keep { 20_000.0 } else { 3e6 };
        match freqplan::align(&self.plan, &seen, self.lo_trim_hz, search, tol) {
            Some((t, _)) if keep => {
                // Drift is slow: move part of the way.
                self.lo_trim_hz += 0.5 * (t - self.lo_trim_hz);
            }
            Some((t, n)) => {
                self.lo_trim_hz = t;
                self.note = format!(
                    "LO trim {:+.1} kHz: {n} carriers line up with the plan",
                    t / 1e3
                );
            }
            None if !keep => {
                self.note = format!(
                    "No alignment found: {} carriers seen, none (or one) on plan carriers within ±3 MHz",
                    seen.len()
                );
            }
            None => {}
        }
    }

    /// Run `source` through a fresh engine, keeping the VFOs.
    fn start_engine(&mut self, source: Box<dyn decsat_io::IqSource>) {
        // A live radio's rate divided first, when the Decimation picker says
        // so: the span, the VFOs and the waterfall all follow the new rate.
        let source = if source.is_live() {
            decsat_io::Decimate::wrap(source, self.decimation)
        } else {
            source
        };
        let rate = source.sample_rate();
        // Every local source goes through the mirror: off, it costs a flag
        // read a block; on (a high-side LNB, or a file ticked Flip), the
        // band comes out the right way round.
        self.engine = None;
        self.sync_mirror();
        let source = Box::new(decsat_io::Mirror::new(source, self.mirror.clone()));
        let mut eng = remote_panel::AnyEngine::Local(Engine::start(source, self.opts.clone()));
        if self.paused {
            eng.set_paused(true);
        }
        // Re-create the VFOs; the new engine numbers them afresh.
        let old = std::mem::take(&mut self.vfos);
        let mut remap = BTreeMap::new();
        for v in old {
            let id = eng.add_vfo(v.settings.clone());
            remap.insert(v.id, id);
            self.vfos.push(UiVfo {
                id,
                settings: v.settings,
            });
        }
        self.selected = self.selected.and_then(|s| remap.get(&s).copied());
        self.statuses.clear();
        self.engine = Some(eng);
        self.history.reset();
        self.last_seq = 0;
        self.row_pacer.clear();
        self.front = FrontStatus::default();
        self.sample_rate = rate;
        self.band.set_span(rate);
    }

    /// Connect to the server with the panel's settings. The result is
    /// collected by [`Self::tick_remote`].
    fn start_remote(&mut self, ctx: &egui::Context) {
        self.stop_source();
        self.path = None;
        self.remote.selected = true;
        self.sdrpp.selected = false;
        let p = decsat_remote::msg::SmartParams {
            fft_size: self.opts.fft_size as u32,
            rows_per_sec: self.opts.rows_per_sec as f32,
            dc_removal: self.opts.dc_removal,
            ..Default::default()
        };
        self.remote.connect(p, ctx);
    }

    /// Retune the server's radio, carrying the VFOs so they stay on their
    /// carriers.
    fn retune_remote(&mut self, tuner_hz: f64) {
        let by = (self.remote.center_hz - tuner_hz) * self.mirror_sign();
        self.remote.center_hz = tuner_hz;
        let Some(c) = &self.remote.control else {
            return;
        };
        c.tune(tuner_hz);
        for v in &mut self.vfos {
            v.settings.offset_hz += by;
            if let Some(e) = &self.engine {
                e.carry_vfo(v.id, v.settings.clone(), by);
            }
        }
    }

    /// Each frame: the connection coming up, and news from the server.
    fn tick_remote(&mut self) {
        use remote_panel::{AnyEngine, Opened};
        match self.remote.poll_connect() {
            Some(Ok(Opened::Dumb(src))) => {
                self.remote.control = Some(src.control());
                self.remote.running = true;
                self.remote.status = format!("Connected: {}", decsat_io::IqSource::describe(&src));
                self.note = self.remote.status.clone();
                self.start_engine(Box::new(src));
            }
            Some(Ok(Opened::Smart(mut eng))) => {
                let rate = eng.sample_rate();
                self.remote.control = Some(eng.control());
                self.remote.running = true;
                self.remote.status = "Connected: decoding on the server".into();
                self.note = self.remote.status.clone();
                let old = std::mem::take(&mut self.vfos);
                let mut remap = BTreeMap::new();
                for v in old {
                    let id = eng.add_vfo(v.settings.clone());
                    remap.insert(v.id, id);
                    self.vfos.push(UiVfo {
                        id,
                        settings: v.settings,
                    });
                }
                self.selected = self.selected.and_then(|s| remap.get(&s).copied());
                self.statuses.clear();
                self.engine = Some(AnyEngine::Remote(eng));
                self.history.reset();
                self.last_seq = 0;
                self.row_pacer.clear();
                self.front = FrontStatus::default();
                self.sample_rate = rate;
                self.band.set_span(rate);
            }
            Some(Err(e)) => {
                self.remote.status = e.to_string();
                self.note = self.remote.status.clone();
            }
            None => {}
        }
        let Some(c) = self.remote.control.clone() else {
            return;
        };
        if let Some(n) = c.take_note() {
            self.note = format!("Server: {n}");
        }
        if let Some(why) = c.ended() {
            self.stop_source();
            self.remote.status = format!("Disconnected: {why}");
            self.note = self.remote.status.clone();
            return;
        }
        let Some(AnyEngine::Remote(e)) = &self.engine else {
            return;
        };
        for (id, why) in e.take_gone() {
            self.vfos.retain(|v| v.id != id);
            self.statuses.remove(&id);
            self.note = format!("Server: {why}");
        }
        for id in e.take_camp_updates() {
            if let (Some(s), Some(v)) = (
                e.vfo_settings(id),
                self.vfos.iter_mut().find(|v| v.id == id),
            ) {
                v.settings = s;
            }
        }
    }

    /// The remote window and what it asks for.
    fn remote_window(&mut self, ctx: &egui::Context) {
        let actions = {
            let engine = self.engine.as_ref().and_then(|e| e.remote());
            self.remote.show(ctx, engine)
        };
        for a in actions {
            match a {
                remote_panel::RemoteAction::StopLocal => self.stop_source(),
                remote_panel::RemoteAction::Camp(server_id) => {
                    if let Some(e) = self.engine.as_ref().and_then(|e| e.remote()) {
                        let id = e.camp(server_id);
                        if let Some(s) = e.vfo_settings(id) {
                            self.vfos.push(UiVfo { id, settings: s });
                            self.selected = Some(id);
                        }
                    }
                }
            }
        }
    }

    /// Open the network stream with the panel's settings.
    fn start_net(&mut self) {
        self.net_auto_switches = 0;
        self.stop_source();
        self.path = None;
        let mut s = self.net_settings.clone();
        match decsat_io::NetIqSettings::parse_url(&self.net_url) {
            Ok((mode, addr)) => {
                s.mode = mode;
                s.addr = addr;
            }
            Err(e) => {
                self.note = format!("Network IQ: {e}");
                return;
            }
        }
        match decsat_io::NetIqSource::open(s) {
            Ok(src) => {
                self.net_control = Some(src.control());
                self.net_running = true;
                self.net_selected = true;
                self.sample_rate = decsat_io::IqSource::sample_rate(&src);
                self.rf_center_mhz = self.mix(self.net_lo_hz, self.net_settings.center_hz) / 1e6;
                self.note = format!("Network IQ: {}", decsat_io::IqSource::describe(&src));
                self.start_engine(Box::new(src));
            }
            Err(e) => self.note = format!("Network IQ: {e}"),
        }
    }

    /// Auto-detect: once the arrival rate has been off the rate set for 5 s
    /// ([`decsat_io::NetIqControl::rate_warning`]), adopt it and reconnect.
    /// Runs every frame, the window open or not.
    fn net_auto_rate(&mut self) {
        if !self.net_running || !self.net_auto_rate || self.net_auto_switches >= 2 {
            return;
        }
        let Some(c) = &self.net_control else { return };
        if c.is_rtl_tcp() {
            return; // the rate is the one we asked the server for
        }
        if let Some(r) = c.rate_warning(self.net_settings.sample_rate) {
            let was = self.net_settings.sample_rate;
            self.net_settings.sample_rate = r;
            let n = self.net_auto_switches + 1;
            self.start_net();
            self.net_auto_switches = n;
            self.note = format!(
                "Network IQ: rate auto-detected, {:.3} MS/s (was set to {:.3}); {}",
                r / 1e6,
                was / 1e6,
                self.note.trim_start_matches("Network IQ: ")
            );
        }
    }

    /// Network IQ's settings. The stream carries neither rate nor frequency,
    /// so both are entered; an rtl_tcp server is recognised and tuned.
    fn net_panel(&mut self, ctx: &egui::Context) {
        let mut open = self.net_open;
        egui::Window::new("Network IQ (SDR++, GNU Radio, rtl_tcp)")
            .open(&mut open)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label("From");
                    ui.add(egui::TextEdit::singleline(&mut self.net_url).desired_width(200.0));
                });
                ui.label(
                    "tcp://HOST:PORT connects (SDR++ IQ Exporter: TCP (Server)); \
                     listen://0.0.0.0:PORT waits for a sender (TCP (Client)); \
                     udp://0.0.0.0:PORT takes UDP.",
                );
                ui.horizontal(|ui| {
                    ui.label("Sample type");
                    egui::ComboBox::from_id_salt("net_iq")
                        .selected_text(self.net_settings.sample.label())
                        .show_ui(ui, |ui| {
                            for t in decsat_io::NetSample::ALL {
                                ui.selectable_value(&mut self.net_settings.sample, t, t.label());
                            }
                        });
                });
                ui.horizontal(|ui| {
                    ui.label("Sample rate MS/s");
                    let mut f = self.net_settings.sample_rate / 1e6;
                    if ui
                        .add(egui::DragValue::new(&mut f).speed(0.01).range(0.001..=100.0).max_decimals(6))
                        .changed()
                    {
                        self.net_settings.sample_rate = f * 1e6;
                    }
                    ui.checkbox(&mut self.net_auto_rate, "auto-detect")
                        .on_hover_text("When what arrives is more than 1.5 % off the rate set (5 s measured), switch to it and reconnect");
                });
                decimation::row(
                    ui,
                    &mut self.decimation,
                    self.net_running,
                    self.net_settings.sample_rate,
                );
                ui.horizontal(|ui| {
                    ui.label("Sender's MHz");
                    let mut f = self.net_settings.center_hz / 1e6;
                    if ui
                        .add(egui::DragValue::new(&mut f).speed(0.1).range(0.0..=30000.0).max_decimals(6))
                        .changed()
                    {
                        self.net_settings.center_hz = (f * 1e6).round();
                        if let Some(c) = &self.net_control {
                            let _ = c.tune(self.net_settings.center_hz);
                        }
                        self.rf_center_mhz = self.mix(self.net_lo_hz, self.net_settings.center_hz) / 1e6;
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("LNB LO MHz (0=direct)");
                    let mut f = self.net_lo_hz / 1e6;
                    if ui.add(egui::DragValue::new(&mut f).range(0.0..=30000.0)).changed() {
                        self.net_lo_hz = f * 1e6;
                        self.rf_center_mhz = self.mix(self.net_lo_hz, self.net_settings.center_hz) / 1e6;
                    }
                });
                // set inside the borrow of `net_control`, acted on after it
                let mut use_rate = None;
                if let Some(c) = &self.net_control {
                    let rate = c
                        .measured_rate()
                        .map(|r| format!(", arriving at {:.3} MS/s", r / 1e6))
                        .unwrap_or_default();
                    let dropped = match c.overflows() {
                        0 => String::new(),
                        n => format!(", {n} buffers dropped"),
                    };
                    ui.label(format!("{}{rate}{dropped}", c.state()));
                    // A wrong rate scales every frequency and symbol rate read
                    // from the stream, so fixed-rate decoders never lock.
                    if let Some(r) = c.rate_warning(self.net_settings.sample_rate) {
                        ui.colored_label(
                            egui::Color32::from_rgb(0xff, 0xb0, 0x40),
                            format!(
                                "The rate set ({:.3} MS/s) does not match what arrives: the sender is likely at {:.3} MS/s.                                  Frequencies and symbol rates read {:+.1} % off until it is set.",
                                self.net_settings.sample_rate / 1e6,
                                r / 1e6,
                                (self.net_settings.sample_rate / r - 1.0) * 100.0,
                            ),
                        );
                        if ui.button(format!("Use {:.3} MS/s (reconnect)", r / 1e6)).clicked() {
                            use_rate = Some(r);
                        }
                    }
                    if c.is_rtl_tcp() {
                        ui.label("rtl_tcp server: the frequency is tuned from here.");
                    } else {
                        ui.label("Tune at the sender; the frequency here only labels the band.");
                    }
                }
                if let Some(r) = use_rate {
                    self.net_settings.sample_rate = r;
                    self.start_net();
                }
                ui.label("Main Start/Stop controls the stream. Address, type and rate changes need a restart.");
                if self.net_running && ui.button("Apply settings (reconnect)").clicked() {
                    self.start_net();
                }
                if self.note.starts_with("Network IQ") {
                    ui.label(&self.note);
                }
            });
        self.net_open = open;
    }

    #[cfg(all(windows, feature = "rtl"))]
    fn start_rtl(&mut self) {
        self.stop_source();
        self.path = None;
        match decsat_io::RtlSource::open(self.rtl_settings.clone()) {
            Ok(src) => {
                self.rtl_control = Some(src.control());
                self.rtl_running = true;
                self.rtl_selected = true;
                self.sample_rate = decsat_io::IqSource::sample_rate(&src);
                self.rf_center_mhz = self.mix(
                    self.rtl_settings.lnb_lo_hz,
                    self.rtl_settings.center_hz as f64,
                ) / 1e6;
                self.note = format!("RTL-SDR started @ {:.3} MS/s", self.sample_rate / 1e6);
                self.start_engine(Box::new(src));
            }
            Err(e) => self.note = format!("RTL-SDR: {e}"),
        }
    }
    #[cfg(all(windows, feature = "rtl"))]
    fn rtl_panel(&mut self, ctx: &egui::Context) {
        let mut open = self.rtl_open;
        let tuner = self.rtl_control.as_ref().and_then(|c| c.tuner_info());
        let min_mhz = tuner
            .as_ref()
            .map(|t| t.min_hz as f64 / 1e6)
            .unwrap_or(24.0);
        let max_mhz = tuner
            .as_ref()
            .map(|t| t.max_hz as f64 / 1e6)
            .unwrap_or(2200.0);
        egui::Window::new("RTL-SDR USB dongle (RX)").open(&mut open).show(ctx,|ui|{
            if let Some(t)=&tuner { ui.label(format!("Tuner: {} · {:.0}–{:.0} MHz",t.name,min_mhz,max_mhz)); }
            else {ui.label("Tuner: detected at receiver start; upper range depends on tuner chip");}
            ui.horizontal(|ui|{ui.label("Device index");ui.add(egui::DragValue::new(&mut self.rtl_settings.device_index).range(0..=31));});
            ui.horizontal(|ui|{ui.label("Tuner MHz");let mut f=self.rtl_settings.center_hz as f64/1e6;
                if ui.add(egui::DragValue::new(&mut f).speed(0.1).range(min_mhz..=max_mhz)).changed(){self.rtl_settings.center_hz=(f*1e6) as u32;if let Some(c)=&self.rtl_control{c.tune(self.rtl_settings.center_hz);}self.rf_center_mhz=self.mix(self.rtl_settings.lnb_lo_hz,self.rtl_settings.center_hz as f64)/1e6;}
                ui.checkbox(&mut self.rtl_settings.bias_tee,"Bias tee")
                    .on_hover_text("4.5 V on the antenna port (RTL-SDR Blog V3/V4 and alike): powers an LNA or active antenna, not an LNB (13/18 V: use an inserter). Needs librtlsdr 0.6+ or the RTL-SDR Blog DLL. Applies at the next start; off again when the receiver stops and at every start of DecSAT.");
            });
            ui.horizontal(|ui|{ui.label("LNB LO MHz");let mut f=self.rtl_settings.lnb_lo_hz/1e6;
                if ui.add(egui::DragValue::new(&mut f).range(0.0..=30000.0)).changed(){self.rtl_settings.lnb_lo_hz=f*1e6;self.rf_center_mhz=self.mix(self.rtl_settings.lnb_lo_hz,self.rtl_settings.center_hz as f64)/1e6;}
            });
            ui.horizontal(|ui|{ui.label("Sample rate MS/s");egui::ComboBox::from_id_salt("rtl_rate")
                .selected_text(format!("{:.3}",self.rtl_settings.rate as f64/1e6)).show_ui(ui,|ui|{
                    for (label,rate) in [("0.96",960000),("1.024",1024000),("1.8",1800000),("2.048",2048000),("2.4",2400000),("2.56",2560000),("3.2",3200000)]{
                        ui.selectable_value(&mut self.rtl_settings.rate,rate,label);
                    }
                });
            });
            decimation::row(ui, &mut self.decimation, self.rtl_control.is_some(), self.rtl_settings.rate as f64);
            if ui.checkbox(&mut self.rtl_settings.manual_gain,"Manual tuner gain").changed()&& let Some(c)=&self.rtl_control{c.gain(self.rtl_settings.manual_gain,self.rtl_settings.gain_tenths);}
            if self.rtl_settings.manual_gain {
                if let Some(info)=tuner.as_ref().filter(|t|!t.gains_tenths.is_empty()) {
                    let current=self.rtl_settings.gain_tenths;
                    egui::ComboBox::from_id_salt("rtl_supported_gain").selected_text(format!("{:.1} dB",info.nearest_gain(current) as f64/10.0)).show_ui(ui,|ui|{
                        for &gain in &info.gains_tenths {
                            if ui.selectable_value(&mut self.rtl_settings.gain_tenths,gain,format!("{:.1} dB",gain as f64/10.0)).changed()
                                && let Some(c)=&self.rtl_control{c.gain(true,gain);}
                        }
                    });
                } else {
                    ui.label("Gain steps available after starting the RTL receiver");
                }
            }
            if self.rtl_settings.bias_tee {ui.colored_label(egui::Color32::from_rgb(255,190,80),"⚡ Bias tee on: DC goes up the coax when the receiver starts.");}
            ui.label("Frequency and gain apply live. Device index, sample rate and bias tee require restart. LNB power is external.");
            if self.rtl_running && ui.button("Apply settings (restart RTL)").clicked(){self.start_rtl();}
            if self.note.starts_with("RTL-SDR"){ui.label(&self.note);}
        });
        self.rtl_open = open;
    }

    /// Stop whatever is running. The radio's control handle holds the USB
    /// device open, so it goes first, then the engine (whose thread owns the
    /// source); only then can the radio be opened again.
    fn stop_source(&mut self) {
        #[cfg(all(windows, feature = "uhd"))]
        {
            self.uhd_running = false;
            self.uhd_control = None;
        }
        #[cfg(feature = "pluto")]
        {
            self.pluto_running = false;
            self.pluto_control = None;
        }
        #[cfg(all(windows, feature = "rtl"))]
        {
            self.rtl_running = false;
            self.rtl_control = None;
        }
        self.net_running = false;
        self.net_control = None;
        // The connection to an SDR++ server stays: its menu is set while
        // the radio is stopped.
        self.sdrpp.stopped();
        self.remote.running = false;
        self.remote.control = None;
        self.remote.cancel_connect();
        #[cfg(feature = "hackrf")]
        {
            self.live = None;
        }
        self.engine = None;
    }

    #[cfg(all(windows, feature = "uhd"))]
    fn start_uhd(&mut self) {
        self.stop_source();
        self.path = None;
        if !(50e6..=6e9).contains(&self.uhd_settings.center_hz) {
            self.note =
                "UHD: tuner frequency must be between 50 and 6000 MHz (RF minus LNB LO)".into();
            return;
        }
        match decsat_io::UhdSource::open(self.uhd_settings.clone()) {
            Ok(src) => {
                self.uhd_running = true;
                self.uhd_selected = true;
                self.uhd_control = Some(src.control());
                self.sample_rate = decsat_io::IqSource::sample_rate(&src);
                self.rf_center_mhz =
                    self.mix(self.uhd_settings.lnb_lo_hz, self.uhd_settings.center_hz) / 1e6;
                self.note = format!("UHD receiver started @ {:.2} MS/s", self.sample_rate / 1e6);
                self.start_engine(Box::new(src));
            }
            Err(e) => self.note = format!("UHD: {e}"),
        }
    }

    #[cfg(all(windows, feature = "uhd"))]
    fn uhd_panel(&mut self, ctx: &egui::Context) {
        let mut open = self.uhd_open;
        egui::Window::new("UHD B210 / LibreSDR (receive)")
            .open(&mut open)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label("UHD device args");
                    ui.text_edit_singleline(&mut self.uhd_settings.device_args);
                });
                ui.label(
                    "Verified LibreSDR: serial=3KO25DW. Other devices: type=b200 or serial=...",
                );
                ui.horizontal(|ui| {
                    ui.label("Tuned MHz");
                    let mut f = self.uhd_settings.center_hz / 1e6;
                    if ui
                        .add(egui::DragValue::new(&mut f).speed(0.1).range(50.0..=6000.0))
                        .changed()
                    {
                        self.uhd_settings.center_hz = f * 1e6;
                        if let Some(c) = &self.uhd_control {
                            c.tune(self.uhd_settings.center_hz);
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("LNB LO MHz (0 = direct)");
                    let mut lo = self.uhd_settings.lnb_lo_hz / 1e6;
                    if ui
                        .add(
                            egui::DragValue::new(&mut lo)
                                .speed(1.0)
                                .range(0.0..=30000.0),
                        )
                        .changed()
                    {
                        self.uhd_settings.lnb_lo_hz = lo * 1e6;
                        self.rf_center_mhz = self
                            .mix(self.uhd_settings.lnb_lo_hz, self.uhd_settings.center_hz)
                            / 1e6;
                    }
                });
                ui.label("Main frequency = LNB LO ± tuner IF. LNB power is external.");
                ui.horizontal(|ui| {
                    ui.label("Sample rate MS/s");
                    let rate = &mut self.uhd_settings.rate;
                    egui::ComboBox::from_id_salt("uhd_rate")
                        .selected_text(format!("{:.2}", *rate / 1e6))
                        .show_ui(ui, |ui| {
                            for mhz in [2.0, 4.0, 8.0, 10.0, 16.0, 20.0, 30.72, 40.0, 50.0] {
                                ui.selectable_value(rate, mhz * 1e6, format!("{mhz:.2}"));
                            }
                        });
                });
                decimation::row(
                    ui,
                    &mut self.decimation,
                    self.uhd_control.is_some(),
                    self.uhd_settings.rate,
                );
                if ui
                    .add(
                        egui::Slider::new(&mut self.uhd_settings.gain, 0.0..=76.0)
                            .text("RX gain dB"),
                    )
                    .changed()
                    && let Some(c) = &self.uhd_control
                {
                    c.gain(self.uhd_settings.gain);
                }
                ui.horizontal(|ui| {
                    ui.label("RX channel");
                    ui.selectable_value(&mut self.uhd_settings.channel, 0, "A");
                    ui.selectable_value(&mut self.uhd_settings.channel, 1, "B");
                });
                ui.horizontal(|ui| {
                    ui.label("RX antenna");
                    ui.selectable_value(&mut self.uhd_settings.antenna, "RX2".into(), "RX2");
                    ui.selectable_value(&mut self.uhd_settings.antenna, "TX/RX".into(), "TX/RX");
                });
                ui.label(
                    "Frequency and gain apply live. Rate, antenna and RX channel require restart.",
                );
                ui.label("Use the main Start / Stop button to control the selected receiver.");
                if self.uhd_running
                    && ui
                        .button("Apply rate / channel / antenna (restart UHD)")
                        .clicked()
                {
                    self.start_uhd();
                }
                ui.label("LNB power must be supplied externally. This implementation is RX only.");
                if self.note.starts_with("UHD") {
                    ui.label(&self.note);
                }
            });
        self.uhd_open = open;
    }

    /// Start the chosen radio (HackRF or Fobos) with the panel's settings.
    #[cfg(feature = "hackrf")]
    fn start_radio(&mut self) {
        self.stop_source();
        self.path = None;
        // Rust note: both arms yield the same pair — the live control and the
        // source boxed as a trait object — so the engine need not know which.
        let opened: decsat_core::Result<(radio::Live, Box<dyn decsat_io::IqSource>)> =
            match self.radio.device {
                radio::Device::HackRf => decsat_io::HackRfSource::open(self.radio.settings)
                    .map(|src| (radio::Live::HackRf(src.control()), Box::new(src) as _)),
                #[cfg(feature = "fobos")]
                radio::Device::Fobos => {
                    decsat_io::FobosSource::open(self.radio.fobos_settings()).map(|src| {
                        let c = src.control();
                        // The board's nearest rate is what runs.
                        self.radio.fobos.sample_rate = c.settings().sample_rate;
                        (radio::Live::Fobos(c), Box::new(src) as _)
                    })
                }
                #[cfg(feature = "airspy")]
                radio::Device::Airspy => {
                    decsat_io::AirspySource::open(self.radio.airspy_settings()).map(|src| {
                        let c = src.control();
                        self.radio.airspy.sample_rate = c.settings().sample_rate;
                        (radio::Live::Airspy(c), Box::new(src) as _)
                    })
                }
                #[cfg(feature = "sdrplay")]
                radio::Device::Sdrplay => {
                    decsat_io::SdrplaySource::open(self.radio.sdrplay_settings()).map(|src| {
                        let c = src.control();
                        // The LNA state the radio accepted is what runs.
                        self.radio.sdrplay.gains = c.settings().gains;
                        (radio::Live::Sdrplay(c), Box::new(src) as _)
                    })
                }
            };
        match opened {
            Ok((live, src)) => {
                self.live = Some(live);
                self.radio.error = None;
                self.note = format!("Live from the {}.", self.radio.device.short());
                self.start_engine(src);
                self.applied = Some(self.source_key());
            }
            Err(e) => self.radio.error = Some(e.to_string()),
        }
    }

    /// Open a capture, taking rate/centre/format from its name when it says.
    fn open_file(&mut self, path: PathBuf) {
        let g = filename::guess(&path);
        let mut found = Vec::new();
        if let Some(r) = g.rate {
            self.sample_rate = r;
            found.push(format!("rate {}", format::rate(r)));
        }
        if let Some(c) = g.center {
            self.rf_center_mhz = c / 1e6;
            found.push(format!("centre {}", format::freq(c)));
        }
        if let Some(f) = g.format {
            self.format = f;
        }
        self.note = if found.is_empty() {
            "No metadata in the file name: check the sample rate and format.".into()
        } else {
            let wav = decsat_io::probe_capture(&path).is_ok_and(|i| i.wav);
            let from = if wav {
                "From the WAV header"
            } else {
                "From the file name"
            };
            format!("{from}: {}.", found.join(", "))
        };
        self.path = Some(path);
        self.restart();
    }

    /// (Re)start the engine on the current source with the current settings,
    /// keeping the VFOs.
    fn restart(&mut self) {
        if self.sdrpp.running {
            self.start_sdrpp();
            return;
        }
        #[cfg(all(windows, feature = "uhd"))]
        if self.uhd_running {
            self.start_uhd();
            return;
        }
        #[cfg(feature = "pluto")]
        if self.pluto_running {
            self.start_pluto();
            return;
        }
        #[cfg(feature = "hackrf")]
        if self.live.is_some() {
            self.start_radio();
            return;
        }
        let Some(path) = self.path.clone() else {
            return;
        };
        self.stop_source();
        match IqFileReader::open(&path, self.format, self.sample_rate, 1 << 16) {
            Ok(reader) => {
                let reader = reader.with_center_freq(self.rf_center());
                self.start_engine(Box::new(reader));
                self.applied = Some(self.source_key());
            }
            Err(e) => self.note = format!("Cannot open {}: {e}", path.display()),
        }
    }

    /// The settings that need the source restarted (the FFT size does not:
    /// see [`Engine::set_fft_size`]).
    fn source_key(&self) -> (f64, SampleFormat, bool, bool) {
        (
            self.sample_rate,
            self.format,
            self.opts.realtime,
            self.opts.loop_file,
        )
    }

    /// Every VFO on the current clock correction (it is one per receiver).
    fn sync_clock_ppm(&mut self) {
        let ppm = prefs::clock_ppm();
        let stale: Vec<(VfoId, decsat_engine::VfoSettings)> = self
            .vfos
            .iter()
            .filter(|v| v.settings.clock_ppm != ppm)
            .map(|v| {
                let mut s = v.settings.clone();
                s.clock_ppm = ppm;
                (v.id, s)
            })
            .collect();
        for (id, s) in stale {
            self.apply(Action::Update(id, s));
        }
    }

    fn apply(&mut self, a: Action) {
        match a {
            Action::Select(id) => self.selected = id,
            Action::Update(id, s) => {
                if let Some(v) = self.vfos.iter_mut().find(|v| v.id == id) {
                    v.settings = s.clone();
                }
                if let Some(e) = &self.engine {
                    e.update_vfo(id, s);
                }
            }
            Action::Create(mut s) => {
                s.clock_ppm = prefs::clock_ppm();
                if let Some(e) = &mut self.engine {
                    if s.decoder == DecoderKind::IqRecord {
                        let _ = std::fs::create_dir_all(&s.record_dir);
                    }
                    let id = e.add_vfo(s.clone());
                    self.vfos.push(UiVfo { id, settings: s });
                    self.selected = Some(id);
                    self.names += 1;
                }
            }
            Action::Claim(s) => {
                let before = self.vfos.len();
                self.apply(Action::Create(s));
                if self.vfos.len() > before
                    && let Some(v) = self.vfos.last()
                {
                    self.auto_pick.watch(v.id);
                    self.note = format!("{}: auto — Identify, then its decoder", v.settings.name);
                }
            }
            Action::Remove(id) => {
                if let Some(e) = &self.engine {
                    e.remove_vfo(id);
                }
                self.vfos.retain(|v| v.id != id);
                self.statuses.remove(&id);
                if self.selected == Some(id) {
                    self.selected = None;
                }
            }
            Action::Retune(d) => {
                if self.can_retune() {
                    self.set_rf_center(self.rf_center() + d);
                }
            }
            Action::OpenTsViewer(id) => self.ts_viewer.open(id),
            Action::OpenDnsViewer(id) => self.dns_viewer.open(id),
            Action::Watch(id, programme) => self.start_tv(id, programme, None),
            Action::AutoPlay(on) => {
                self.tv_autoplay = on;
                prefs::set_tv_autoplay(on);
            }
            Action::OpenRadarScope(id) => self.radar_scope.open(id),
            Action::PlayAudio(id, key, p) => {
                if let Some(v) = self.vfos.iter().find(|v| v.id == id) {
                    let mut s = v.settings.clone();
                    s.audio_play = Some(key);
                    s.audio_external = p.is_some();
                    self.apply(Action::Update(id, s));
                    // An external player is launched once the relay is up.
                    self.pending_audio = p.map(|p| (id, key, p, std::time::Instant::now()));
                }
            }
            Action::RecordAudio(id, key) => {
                if let Some(v) = self.vfos.iter().find(|v| v.id == id) {
                    let mut s = v.settings.clone();
                    s.audio_record = key;
                    if key.is_some() {
                        let _ = std::fs::create_dir_all(&s.record_dir);
                    }
                    self.apply(Action::Update(id, s));
                }
            }
            Action::StopAudio(id) => {
                if let Some(v) = self.vfos.iter().find(|v| v.id == id) {
                    let mut s = v.settings.clone();
                    s.audio_play = None;
                    self.apply(Action::Update(id, s));
                }
                self.pending_audio = None;
            }
            Action::TakeUdpTs(id, dst) => {
                // The player is on the other flow's services: it stops.
                if self.tv.vfo == Some(id) {
                    self.stop_tv();
                }
                if let Some(v) = self.vfos.iter().find(|v| v.id == id) {
                    let mut s = v.settings.clone();
                    s.udp_ts = Some(dst);
                    self.apply(Action::Update(id, s));
                }
            }
            Action::Play(id, p) => {
                // The server starts with the VFO's next TS frame; the player
                // is launched once it is up (see `launch_pending_player`).
                if let Some(v) = self.vfos.iter().find(|v| v.id == id)
                    && !v.settings.ts_tcp_on
                {
                    let mut s = v.settings.clone();
                    s.ts_tcp_on = true;
                    self.apply(Action::Update(id, s));
                }
                self.pending_player = Some((id, p, std::time::Instant::now()));
            }
        }
    }

    /// Play service `programme` of VFO `id`'s TS in the app (the first with
    /// pictures, else the first, when `None`), with sound `audio`: a new
    /// tap on the VFO's stream for a new player.
    fn start_tv(&mut self, id: VfoId, programme: Option<u16>, audio: Option<u16>) {
        let Some(v) = self.vfos.iter().find(|v| v.id == id) else {
            return;
        };
        let ts = self
            .statuses
            .get(&id)
            .and_then(|st| st.fec.as_ref())
            .and_then(|f| f.ts.as_ref());
        let progs = ts.map_or(&[][..], |t| &t.report.programmes[..]);
        let p = programme
            .and_then(|n| progs.iter().find(|p| p.number == n))
            .or_else(|| {
                progs
                    .iter()
                    .find(|p| p.streams.iter().any(|e| e.is_video()))
            })
            .or(progs.first())
            .cloned();
        let Some(p) = p else {
            self.note = format!(
                "{}: no services in its transport stream yet (no PAT/PMT seen)",
                v.settings.name
            );
            return;
        };
        // Several seconds of a busy stream's BBFRAMEs (a batch each, a few
        // kB): a stall of ffmpeg's reading must not cut holes in the
        // stream, as a full tap drops the batch that does not fit. Its
        // video's last keyframe on is handed over first.
        let (tap, rx) = decsat_ts::TsTap::new(2048);
        let tap = tap.for_video(tv::selection(&p, audio).video);
        let mut s = v.settings.clone();
        s.ts_tap = Some(tap);
        self.apply(Action::Update(id, s));
        self.tv.start(id, &p, audio, rx);
    }

    /// Auto play: a VFO whose TS has started flowing with a service to show
    /// (a lock) is played, once a lock, while the player is free.
    fn auto_play(&mut self) {
        let now = std::time::Instant::now();
        let ids: std::collections::BTreeSet<VfoId> = self.vfos.iter().map(|v| v.id).collect();
        self.lock_seen.retain(|id, _| ids.contains(id));
        let mut start = None;
        for v in &self.vfos {
            let ts = self
                .statuses
                .get(&v.id)
                .and_then(|st| st.fec.as_ref())
                .and_then(|f| f.ts.as_ref());
            let packets = ts.map_or(0, |t| t.packets);
            let seen = self.lock_seen.entry(v.id).or_insert(LockSeen {
                packets,
                changed: now,
                played: false,
            });
            if packets != seen.packets {
                seen.packets = packets;
                seen.changed = now;
            }
            // Packets that stopped coming for a while: the lock is gone, and
            // the next one plays again.
            if packets == 0 || now - seen.changed > LOCK_LOST {
                seen.played = false;
                continue;
            }
            let has_service = ts.is_some_and(|t| {
                t.report
                    .programmes
                    .iter()
                    .any(|p| p.streams.iter().any(|e| e.is_video() || e.is_audio()))
            });
            if self.tv_autoplay && !seen.played && has_service && start.is_none() {
                seen.played = true;
                if self.tv.is_idle() {
                    start = Some(v.id);
                }
            }
        }
        if let Some(id) = start {
            self.start_tv(id, None, None);
        }
    }

    /// Play a recorded TS file in the player (the VFO playing, if any, gives
    /// its tap up).
    fn play_ts_file(&mut self, path: PathBuf) {
        self.stop_tv();
        self.tv.open_file(path);
    }

    /// Close the player and give its tap up.
    fn stop_tv(&mut self) {
        if let Some(id) = self.tv.vfo
            && let Some(v) = self.vfos.iter().find(|v| v.id == id)
            && v.settings.ts_tap.is_some()
        {
            let mut s = v.settings.clone();
            s.ts_tap = None;
            self.apply(Action::Update(id, s));
        }
        self.tv.close();
    }

    /// Set VFO `id`'s BISS key as typed.
    fn set_biss_key(&mut self, id: VfoId, key: String) {
        if let Some(v) = self.vfos.iter().find(|v| v.id == id)
            && v.settings.biss_key != key
        {
            let mut s = v.settings.clone();
            s.biss_key = key;
            self.apply(Action::Update(id, s));
        }
    }

    /// Keep BISS keys that fit, by carrier; give a scrambled carrier with
    /// no key typed the one kept for it.
    fn remember_biss_keys(&mut self) {
        let centre = self.rf_center();
        let mut give = Vec::new();
        for v in &self.vfos {
            let Some(ts) = self
                .statuses
                .get(&v.id)
                .and_then(|st| st.fec.as_ref())
                .and_then(|f| f.ts.as_ref())
            else {
                continue;
            };
            let rf = (centre > 0.0).then_some(centre + v.settings.offset_hz);
            if let Some(key) = self.biss.check(&self.satellite, v.id, rf, &v.settings, ts) {
                give.push((v.id, key, rf.unwrap_or(0.0)));
            }
        }
        for (id, key, rf) in give {
            let name = self
                .vfos
                .iter()
                .find(|v| v.id == id)
                .map(|v| v.settings.name.clone())
                .unwrap_or_default();
            self.note = format!("{name}: the BISS key kept for {} put in", format::freq(rf));
            self.set_biss_key(id, key);
        }
    }

    /// Launch a player on a multicast audio stream once its relay is ready.
    fn launch_pending_audio(&mut self) {
        let Some((id, key, p, since)) = self.pending_audio else {
            return;
        };
        let g = self
            .statuses
            .get(&id)
            .and_then(|st| st.fec.as_ref())
            .and_then(|f| f.gse.as_ref());
        let ready = g.filter(|g| g.audio_playing == Some(key));
        if let Some(e) = ready.and_then(|g| g.audio_error.clone()) {
            self.note = e;
            self.pending_audio = None;
        } else if let Some(t) = ready.and_then(|g| g.audio_target.clone()) {
            let what = match t {
                decsat_ip::PlayTarget::Sdp(path) => path.display().to_string(),
                decsat_ip::PlayTarget::Http(addr) => player::http_url(addr),
            };
            self.note = match player::launch(p, &what) {
                Ok(()) => format!("{} opening {what}", p.name()),
                Err(e) => e,
            };
            self.pending_audio = None;
        } else if since.elapsed().as_secs() > 15 {
            self.note = format!("{}: the stream did not start", p.name());
            self.pending_audio = None;
        }
    }

    /// Launch a player asked for with ▶ once its VFO's TCP server is up.
    fn launch_pending_player(&mut self) {
        let Some((id, p, since)) = self.pending_player else {
            return;
        };
        let server = self
            .statuses
            .get(&id)
            .and_then(|st| st.fec.as_ref())
            .and_then(|f| f.ts.as_ref())
            .and_then(|t| t.tcp.as_ref().map(|(a, _)| *a));
        if let Some(addr) = server {
            let url = player::http_url(addr);
            self.note = match player::launch(p, &url) {
                Ok(()) => format!("{} opening {url}", p.name()),
                Err(e) => e,
            };
            self.pending_player = None;
        } else if since.elapsed().as_secs() > 15 {
            self.note = format!(
                "{}: no TS server — is the VFO locked on a TS carrier, and its TCP address free?",
                p.name()
            );
            self.pending_player = None;
        }
    }

    /// Keep the VFOs on their carriers when the radio is retuned — dragging
    /// the band past its edge, the frequency bar, the HackRF panel: each
    /// moves by the retune's opposite, as in SDR++, and its decoder carries
    /// on. (They used to keep their place in the span and sweep across the
    /// band, learning their last carrier's findings onto every carrier they
    /// crossed.) A file's centre only labels its axis: nothing moves.
    #[cfg(feature = "hackrf")]
    fn carry_vfos(&mut self) {
        let now = self.radio.settings.center_hz;
        // `Option::replace` stores the new value and hands back the old.
        let Some(was) = self.tuned_hz.replace(now) else {
            return;
        };
        if was == now || self.path.is_some() {
            return;
        }
        // Mirrored, a carrier moves the other way across the span.
        let by = (was as f64 - now as f64) * self.mirror_sign();
        for v in &mut self.vfos {
            v.settings.offset_hz += by;
            if let Some(e) = &self.engine {
                e.carry_vfo(v.id, v.settings.clone(), by);
            }
        }
    }

    /// Put a beacon-decoder VFO on a beacon at `rf_hz`: a live radio is
    /// retuned so it sits a quarter of the span right of the centre (clear
    /// of the DC spike); a recording must hold it already. The VFO is made
    /// against the tuning as it is, then the retune carries it into place.
    fn tune_to_beacon(&mut self, rf_hz: f64, name: String) {
        let centre = self.rf_center();
        if centre <= 0.0 {
            self.note = "Set the radio's frequency and LNB LO first".into();
            return;
        }
        let span = self.band.span().max(1.0);
        let bw = 200e3f64.min(span / 4.0);
        let live = self.can_retune();
        if !live && (rf_hz - centre).abs() > span / 2.0 - bw / 2.0 {
            self.note = format!(
                "{name} ({}) is outside this recording's span",
                format::freq(rf_hz)
            );
            return;
        }
        let mut s =
            decsat_engine::VfoSettings::new(name.clone(), rf_hz - centre, bw, DecoderKind::Beacon);
        s.record_dir = band_view::default_record_dir();
        self.apply(Action::Create(s));
        if live {
            self.set_rf_center(rf_hz - span / 4.0);
        }
        self.note = format!("{name}: {}", format::freq(rf_hz));
    }

    /// Mark every satellite's beacons on the waterfall, or go back to the
    /// marks there were before (the toolbar's satellite's, when unknown).
    fn set_all_beacons(&mut self, on: bool) {
        if on == (self.beacon_marks == beacon_list::ALL) {
            return;
        }
        if on {
            // `mem::replace` puts the new value in and hands back the old.
            self.beacon_marks_before =
                std::mem::replace(&mut self.beacon_marks, beacon_list::ALL.to_string());
        } else {
            self.beacon_marks = match self.beacon_marks_before.as_str() {
                "" | beacon_list::ALL => "auto".to_string(),
                before => before.to_string(),
            };
        }
        prefs::set_beacon_marks(&self.beacon_marks);
    }

    /// Save the spectrum and waterfall (or the whole window) as a PNG in the
    /// output folder, named by RF and UTC time, with a caption in it.
    pub(crate) fn take_snapshot(&mut self, ctx: &egui::Context, area: snapshot::Area) {
        if self.snapshot.busy() {
            return;
        }
        let (when, stamp) = session_log::utc(std::time::SystemTime::now());
        let rf = self.rf_center();
        let sat = if self.satellite.is_empty() {
            "unnamed".to_string()
        } else {
            self.satellite.clone()
        };
        let tag = if rf > 0.0 {
            format!("{:.4}MHz", rf / 1e6)
        } else {
            "norf".into()
        };
        let what = match area {
            snapshot::Area::Band => "band",
            snapshot::Area::Window => "window",
        };
        let path = prefs::output_dir().join(format!(
            "decsat-{}-{tag}-{stamp}-{what}.png",
            sat.replace([' ', '/', '\\', ':'], "_")
        ));
        // Short lines: the band may be narrower than the window.
        let mut caption = format!("DecSAT · {when} UTC\n{}\n", self.source_caption());
        if rf > 0.0 {
            caption += &format!("RF centre {} · ", format::freq(rf));
        }
        caption += &format!("span {}", format::rate(self.sample_rate));
        #[cfg(feature = "hackrf")]
        if self.path.is_none() {
            caption += &format!(
                "\ntuned {} · LNB LO {}",
                format::freq(self.radio.settings.center_hz as f64),
                format::freq(self.radio.lnb_lo_mhz * 1e6)
            );
        }
        if self.lo_trim_hz != 0.0 {
            caption += &format!(" · trim {:+.3} kHz", self.lo_trim_hz / 1e3);
        }
        caption += &format!("\nSatellite: {sat} · {} VFO", self.vfos.len());
        self.snapshot.request(ctx, area, path.clone(), caption);
        self.log
            .note(&format!("snapshot ({what}): {}", path.display()));
    }

    /// The source in words, for captions.
    fn source_caption(&self) -> String {
        if let Some(p) = &self.path {
            return p.file_name().map_or_else(
                || p.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            );
        }
        #[cfg(feature = "hackrf")]
        {
            let live = if self.live.is_some() {
                "live"
            } else {
                "stopped"
            };
            format!(
                "{} {live}, {}",
                self.radio.device.name(),
                format::rate(self.radio.sample_rate() as f64)
            )
        }
        #[cfg(not(feature = "hackrf"))]
        "no source".to_string()
    }

    /// Switch the session log on or off (and remember the choice).
    pub(crate) fn set_session_log(&mut self, on: bool) {
        if on {
            self.log.start(&prefs::output_dir());
            self.note = match (&self.log.error, self.log.path()) {
                (Some(e), _) => format!("Session log not started: {e}"),
                (None, Some(p)) => format!("Session log: {}", p.display()),
                (None, None) => String::new(),
            };
        } else {
            self.log.stop();
            self.note = "Session log stopped.".into();
        }
        prefs::set_session_log(on);
    }

    /// The source is a running HackRF, so the view can tune it.
    fn can_retune(&self) -> bool {
        #[cfg(all(windows, feature = "uhd"))]
        if self.uhd_running {
            return self.uhd_control.is_some();
        }
        #[cfg(feature = "pluto")]
        if self.pluto_running {
            return self.pluto_control.is_some();
        }
        #[cfg(all(windows, feature = "rtl"))]
        if self.rtl_running {
            return self.rtl_control.is_some();
        }
        if self.remote.running {
            return !self.remote.is_shared();
        }
        if self.net_running {
            return self.net_control.as_ref().is_some_and(|c| c.is_rtl_tcp());
        }
        if self.sdrpp.running {
            return true;
        }
        #[cfg(feature = "hackrf")]
        {
            self.path.is_none() && self.live.is_some()
        }
        #[cfg(not(feature = "hackrf"))]
        {
            false
        }
    }

    /// Set the RF frequency of the span's centre: retune a live HackRF (RF −
    /// LO), relabel a file's axis, or pre-set the radio before Start.
    fn set_rf_center(&mut self, rf: f64) {
        // The readout shows the trimmed RF; the tuning is without the trim.
        let rf = if rf > 0.0 { rf - self.lo_trim_hz } else { rf };
        if self.remote.selected && self.path.is_none() {
            self.retune_remote(self.unmix(self.remote.lo_hz, rf).max(0.0));
            self.rf_center_mhz = rf / 1e6;
            return;
        }
        if self.sdrpp.selected && self.path.is_none() {
            self.sdrpp_set_rf(rf);
            return;
        }
        if self.net_selected && self.path.is_none() {
            let if_hz = self.unmix(self.net_lo_hz, rf).max(0.0);
            self.net_settings.center_hz = if_hz.round();
            self.rf_center_mhz = rf / 1e6;
            self.note = match self.net_control.as_ref().map(|c| c.tune(if_hz)) {
                Some(Ok(true)) => "Network IQ: rtl_tcp server retuned".into(),
                Some(Err(e)) => format!("Network IQ: retune failed: {e}"),
                _ => "Network IQ: band relabelled; tune the sender to match".into(),
            };
            return;
        }
        #[cfg(all(windows, feature = "rtl"))]
        if self.rtl_selected && self.path.is_none() {
            let if_hz = self.unmix(self.rtl_settings.lnb_lo_hz, rf);
            let info = self.rtl_control.as_ref().and_then(|c| c.tuner_info());
            let (lo, hi) = info
                .as_ref()
                .map(|t| (t.min_hz as f64, t.max_hz as f64))
                .unwrap_or((24e6, 2200e6));
            if !(lo..=hi).contains(&if_hz) {
                self.note = format!(
                    "RTL-SDR {}: tuner IF outside {:.0}–{:.0} MHz",
                    info.as_ref().map(|t| t.name).unwrap_or("unknown"),
                    lo / 1e6,
                    hi / 1e6
                );
                return;
            }
            self.rtl_settings.center_hz = if_hz as u32;
            self.rf_center_mhz = rf / 1e6;
            if let Some(c) = &self.rtl_control {
                c.tune(self.rtl_settings.center_hz);
                self.note = "RTL-SDR live frequency tuning applied".into();
            } else {
                self.note = "RTL-SDR frequency preset for next start".into();
            }
            return;
        }
        #[cfg(feature = "pluto")]
        if self.pluto_running || (self.pluto_selected && self.path.is_none()) {
            let if_hz = self.unmix(self.pluto_settings.lnb_lo_hz, rf);
            if !(70e6..=6e9).contains(&if_hz) {
                self.note = "Pluto IF must be within 70-6000 MHz".into();
                return;
            }
            self.pluto_settings.center_hz = if_hz;
            if let Some(c) = &self.pluto_control
                && let Err(e) = c.set_center(if_hz)
            {
                self.note = format!("PlutoSDR: {e}");
            }
            self.rf_center_mhz = rf / 1e6;
            return;
        }
        #[cfg(all(windows, feature = "uhd"))]
        if self.uhd_running {
            let if_hz = self.unmix(self.uhd_settings.lnb_lo_hz, rf);
            if !(50e6..=6e9).contains(&if_hz) {
                self.note = "UHD: requested RF/LO produces an IF outside 50-6000 MHz".into();
                return;
            }
            self.uhd_settings.center_hz = if_hz;
            if let Some(c) = &self.uhd_control {
                c.tune(if_hz);
            }
            self.rf_center_mhz = rf / 1e6;
            return;
        }
        #[cfg(all(windows, feature = "uhd"))]
        if self.uhd_selected && self.path.is_none() {
            let if_hz = self.unmix(self.uhd_settings.lnb_lo_hz, rf);
            if !(50e6..=6e9).contains(&if_hz) {
                self.note = "UHD: requested RF/LO produces an IF outside 50–6000 MHz".into();
                return;
            }
            self.uhd_settings.center_hz = if_hz;
            self.rf_center_mhz = rf / 1e6;
            return;
        }
        #[cfg(feature = "hackrf")]
        if self.path.is_none() {
            let (min, max) = (self.radio.device.min_hz(), self.radio.device.max_hz());
            let tuned = self
                .unmix(self.radio.lnb_lo_mhz * 1e6, rf)
                .clamp(min, max)
                .round() as u64;
            self.radio.settings.center_hz = tuned;
            if let Some(c) = &self.live
                && let Err(e) = c.set_center(tuned)
            {
                self.radio.error = Some(e.to_string());
                self.note = e.to_string();
            }
            return;
        }
        self.rf_center_mhz = rf / 1e6;
    }

    fn status_bar(&self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let state = match &self.front.state {
                SourceState::Running if self.engine.is_some() => "playing".to_string(),
                SourceState::Running => "idle".to_string(),
                SourceState::Paused => "paused".to_string(),
                SourceState::Ended => "ended".to_string(),
                SourceState::Failed(e) => format!("failed: {e}"),
            };
            ui.label(if self.front.source.is_empty() {
                "no source".to_string()
            } else {
                self.front.source.clone()
            });
            ui.separator();
            ui.label(state);
            ui.separator();
            let narrow = self.front.carriers.iter().filter(|c| c.narrow).count();
            let carriers = self.front.carriers.len() - narrow;
            ui.label(format!("{carriers} carriers"))
                .on_hover_text("Green brackets: clean carriers. Orange: rough lumps.");
            if narrow > 0 {
                let s = if narrow == 1 { "" } else { "s" };
                ui.label(RichText::new(format!("{narrow} narrow line{s}")).weak())
                    .on_hover_text("CW tones, spurs, comb teeth: the small ticks on the spectrum.");
            }
            ui.separator();
            let secs = self.front.samples as f64 / self.sample_rate.max(1.0);
            ui.label(format!("{secs:.1} s"));
            ui.separator();
            ui.label(format!("front end {:.0}%", self.front.load * 100.0));
            ui.separator();
            let level = decsat_dsp::dot::vector_level();
            ui.label(format!("CPU: {level}"))
                .on_hover_text(vector_help(level));
            if !self.note.is_empty() {
                ui.separator();
                ui.label(RichText::new(&self.note).weak());
            }
        });
    }
}

/// The status bar's tooltip: what each fast path runs on at this CPU's vector
/// level. The LDPC decoder has only an AVX-512 copy and the demapper only an
/// AVX2 one, so they do not all follow the filters.
fn vector_help(level: &str) -> String {
    let (ldpc, demap) = match level {
        "AVX-512" => ("AVX-512", "AVX2"),
        "AVX2" => ("SSE2", "AVX2"),
        other => (other, other),
    };
    format!(
        "Widest vector instructions this CPU can use.\n\
         Filters: {level}\nLDPC decoder: {ldpc}\nLLR demapper: {demap}"
    )
}

impl App {
    /// The radio's own tuning range (tuner frequencies, no LO), Hz.
    fn overview_tuner_range(&self) -> (f64, f64) {
        #[cfg(all(windows, feature = "rtl"))]
        if self.rtl_selected {
            return self
                .rtl_control
                .as_ref()
                .and_then(|c| c.tuner_info())
                .map(|i| (i.min_hz as f64, i.max_hz as f64))
                .unwrap_or((24e6, 1766e6));
        }
        #[cfg(feature = "pluto")]
        if self.pluto_selected {
            return (70e6, 6e9);
        }
        #[cfg(all(windows, feature = "uhd"))]
        if self.uhd_selected {
            return (50e6, 6e9);
        }
        #[cfg(feature = "hackrf")]
        return (self.radio.device.min_hz(), self.radio.device.max_hz());
        #[allow(unreachable_code)]
        (1e6, 6e9)
    }

    /// What the overview adds to a tuner frequency to get RF: the LNB LO of
    /// the chosen radio plus the LO trim, as [`Self::rf_center`] does.
    fn overview_lo(&self) -> f64 {
        let lo = self.source_lo();
        if lo > 0.0 { lo + self.lo_trim_hz } else { lo }
    }

    /// The LNB LO of the chosen radio, Hz, without the LO trim (0 = no LNB).
    /// Each radio keeps its own; this picks the one in use.
    pub(crate) fn source_lo(&self) -> f64 {
        #[allow(unused_mut)]
        let mut lo = if self.net_selected {
            self.net_lo_hz
        } else if self.sdrpp.selected {
            self.sdrpp.lo_hz
        } else if self.remote.selected {
            self.remote.lo_hz
        } else {
            0.0
        };
        #[cfg(feature = "hackrf")]
        if !self.net_selected && !self.remote.selected && !self.sdrpp.selected {
            lo = self.radio.lnb_lo_mhz * 1e6;
        }
        #[cfg(all(windows, feature = "rtl"))]
        if self.rtl_selected {
            lo = self.rtl_settings.lnb_lo_hz;
        }
        #[cfg(feature = "pluto")]
        if self.pluto_selected {
            lo = self.pluto_settings.lnb_lo_hz;
        }
        #[cfg(all(windows, feature = "uhd"))]
        if self.uhd_selected {
            lo = self.uhd_settings.lnb_lo_hz;
        }
        lo
    }

    /// Set the LNB LO of the chosen radio, Hz: the same pick as
    /// [`Self::source_lo`]. The tuner stays where it is, so the RF readout
    /// and the axis move with the LO.
    pub(crate) fn set_source_lo(&mut self, hz: f64) {
        // `'done: { … break 'done; }` is a labelled block: `break` leaves it
        // early, like `return` but only out of the block.
        'done: {
            #[cfg(all(windows, feature = "uhd"))]
            if self.uhd_selected {
                self.uhd_settings.lnb_lo_hz = hz;
                break 'done;
            }
            #[cfg(feature = "pluto")]
            if self.pluto_selected {
                self.pluto_settings.lnb_lo_hz = hz;
                break 'done;
            }
            #[cfg(all(windows, feature = "rtl"))]
            if self.rtl_selected {
                self.rtl_settings.lnb_lo_hz = hz;
                break 'done;
            }
            if self.net_selected {
                self.net_lo_hz = hz;
            } else if self.sdrpp.selected {
                self.sdrpp.lo_hz = hz;
            } else if self.remote.selected {
                self.remote.lo_hz = hz;
            } else {
                #[cfg(feature = "hackrf")]
                {
                    self.radio.lnb_lo_mhz = hz / 1e6;
                }
            }
        }
        if self.path.is_none() {
            self.rf_center_mhz = self.rf_untrimmed() / 1e6;
        }
    }

    /// The range the overview can sweep, in RF (the tuner's range plus LO), Hz.
    fn overview_range(&self) -> (f64, f64) {
        let (min, max) = self.overview_tuner_range();
        let lo = self.overview_lo();
        if self.high_side() && lo > 0.0 {
            // Mirrored: the top of the tuner's range is the bottom of the band.
            return (lo - max, lo - min);
        }
        (min + lo, max + lo)
    }

    /// The RF range of the chosen preset, Hz; `None` for Custom.
    fn overview_preset(&self, scope: usize) -> Option<(f64, f64)> {
        let (min, max) = self.overview_range();
        match scope {
            0 => Some((min, max)),
            1 => {
                let center = self.rf_center();
                Some(((center - 250e6).max(min), (center + 250e6).min(max)))
            }
            3 => Some(sweep_overview::KU_LOW_BAND),
            4 => Some(sweep_overview::KU_HIGH_BAND),
            _ => None,
        }
    }

    fn start_overview(&mut self) {
        if self.overview.busy {
            return;
        }
        let (min, max) = self.overview_range();
        let (lo, hi) = self
            .overview_preset(self.overview.scope)
            .unwrap_or((self.overview.custom_lo * 1e6, self.overview.custom_hi * 1e6));
        if !lo.is_finite() || !hi.is_finite() || lo >= hi || lo < min || hi > max {
            self.note = format!(
                "Overview sweep range must lie within {:.3}–{:.3} MHz (the radio's range plus \
                 the LNB LO), with Start < Stop",
                min / 1e6,
                max / 1e6
            );
            return;
        }
        // Keep both visible frequency fields consistent with the actual selected span.
        self.overview.custom_lo = lo / 1e6;
        self.overview.custom_hi = hi / 1e6;
        // The sweep tunes the radio, so it works in tuner frequencies and puts
        // its points back on the RF axis.
        let rf_offset = self.overview_lo();
        let high_side = self.high_side() && rf_offset > 0.0;
        let a = lnb::tuned(rf_offset, lo, high_side);
        let b = lnb::tuned(rf_offset, hi, high_side);
        let span = sweep_overview::Span {
            lo: a.min(b),
            hi: a.max(b),
            rf_offset,
            high_side,
        };
        let was_running = self.engine.is_some();
        self.stop_source();
        // Dedicated B210 route: do not run the generic retune/3-buffer flush.
        // One UHD device + streamer is held for the whole overview operation.
        #[cfg(all(windows, feature = "uhd"))]
        if self.uhd_selected {
            let mut settings = self.uhd_settings.clone();
            settings.center_hz = (span.lo + span.hi) * 0.5;
            match decsat_io::UhdSource::open(settings) {
                Ok(src) => {
                    self.overview.shared =
                        std::sync::Arc::new(std::sync::Mutex::new(Default::default()));
                    self.overview.min = lo;
                    self.overview.max = hi;
                    self.overview.busy = true;
                    self.overview.restart = was_running;
                    sweep_overview::spawn_uhd(self.overview.shared.clone(), src, span);
                    self.note = "UHD B210 optimized wideband sweep running".into();
                }
                Err(e) => {
                    self.note = format!("UHD B210 overview: {e}");
                    self.restart_selected_overview(was_running);
                }
            }
            return;
        }
        let Some((src, tune)) = self.open_overview_source((span.lo + span.hi) * 0.5) else {
            self.restart_selected_overview(was_running);
            return;
        };
        self.overview.shared = std::sync::Arc::new(std::sync::Mutex::new(Default::default()));
        self.overview.min = lo;
        self.overview.max = hi;
        self.overview.busy = true;
        self.overview.restart = was_running;
        sweep_overview::spawn(self.overview.shared.clone(), src, tune, span);
        self.note = "Wideband sweep running; reception temporarily paused".into();
    }
    #[allow(clippy::type_complexity)]
    fn open_overview_source(
        &mut self,
        frequency: f64,
    ) -> Option<(Box<dyn decsat_io::IqSource>, Box<dyn FnMut(f64) + Send>)> {
        if self.remote.selected {
            self.note = "Remote server: the wideband sweep needs a local radio".into();
            return None;
        }
        if self.net_selected {
            self.note = "Network IQ: the wideband sweep needs a radio DecSAT tunes".into();
            return None;
        }
        if self.sdrpp.selected {
            self.note = "SDR++ server: the wideband sweep needs a local radio".into();
            return None;
        }
        #[cfg(all(windows, feature = "rtl"))]
        if self.rtl_selected {
            let mut settings = self.rtl_settings.clone();
            settings.center_hz = frequency as u32;
            return match decsat_io::RtlSource::open(settings) {
                Ok(source) => {
                    let control = source.control();
                    Some((Box::new(source), Box::new(move |f| control.tune(f as u32))))
                }
                Err(e) => {
                    self.note = format!("RTL sweep: {e}");
                    None
                }
            };
        }
        #[cfg(feature = "pluto")]
        if self.pluto_selected {
            let mut settings = self.pluto_settings.clone();
            settings.center_hz = frequency;
            return match settings
                .settings()
                .map_err(decsat_core::Error::Other)
                .and_then(decsat_io::PlutoSource::open)
            {
                Ok(source) => {
                    let control = source.control();
                    Some((
                        Box::new(source),
                        // A refused step leaves the radio where it was;
                        // the sweep just sees that span again.
                        Box::new(move |f| {
                            let _ = control.set_center(f);
                        }),
                    ))
                }
                Err(e) => {
                    self.note = format!("Pluto sweep: {e}");
                    None
                }
            };
        }
        #[cfg(all(windows, feature = "uhd"))]
        if self.uhd_selected {
            let mut settings = self.uhd_settings.clone();
            settings.center_hz = frequency;
            return match decsat_io::UhdSource::open(settings) {
                Ok(source) => {
                    let control = source.control();
                    Some((Box::new(source), Box::new(move |f| control.tune(f))))
                }
                Err(e) => {
                    self.note = format!("UHD sweep: {e}");
                    None
                }
            };
        }
        // The HackRF, Fobos and Airspy share the radio panel: open whichever
        // it has chosen, tuned to the middle of the sweep.
        #[cfg(feature = "hackrf")]
        {
            type Tune = Box<dyn FnMut(f64) + Send>;
            let opened: decsat_core::Result<(Box<dyn decsat_io::IqSource>, Tune)> =
                match self.radio.device {
                    radio::Device::HackRf => {
                        let mut settings = self.radio.settings;
                        settings.center_hz = frequency as u64;
                        decsat_io::HackRfSource::open(settings).map(|source| {
                            let control = source.control();
                            let tune: Tune = Box::new(move |f| {
                                let _ = control.set_center(f as u64);
                            });
                            (Box::new(source) as _, tune)
                        })
                    }
                    #[cfg(feature = "fobos")]
                    radio::Device::Fobos => {
                        let mut settings = self.radio.fobos_settings();
                        settings.center_hz = frequency as u64;
                        decsat_io::FobosSource::open(settings).map(|source| {
                            let control = source.control();
                            let tune: Tune = Box::new(move |f| {
                                let _ = control.set_center(f as u64);
                            });
                            (Box::new(source) as _, tune)
                        })
                    }
                    #[cfg(feature = "sdrplay")]
                    radio::Device::Sdrplay => {
                        let mut settings = self.radio.sdrplay_settings();
                        settings.center_hz = frequency as u64;
                        decsat_io::SdrplaySource::open(settings).map(|source| {
                            let control = source.control();
                            let tune: Tune = Box::new(move |f| {
                                let _ = control.set_center(f as u64);
                            });
                            (Box::new(source) as _, tune)
                        })
                    }
                    #[cfg(feature = "airspy")]
                    radio::Device::Airspy => {
                        let mut settings = self.radio.airspy_settings();
                        settings.center_hz = frequency as u64;
                        decsat_io::AirspySource::open(settings).map(|source| {
                            let control = source.control();
                            let tune: Tune = Box::new(move |f| {
                                let _ = control.set_center(f as u64);
                            });
                            (Box::new(source) as _, tune)
                        })
                    }
                };
            return match opened {
                Ok(pair) => Some(pair),
                Err(e) => {
                    self.note = format!("{} sweep: {e}", self.radio.device.short());
                    None
                }
            };
        }
        #[allow(unreachable_code)]
        None
    }
    fn restart_selected_overview(&mut self, was_running: bool) {
        if !was_running {
            return;
        }
        if self.remote.selected {
            return;
        }
        if self.net_selected {
            self.start_net();
            return;
        }
        if self.sdrpp.selected {
            self.start_sdrpp();
            return;
        }
        #[cfg(all(windows, feature = "rtl"))]
        if self.rtl_selected {
            self.start_rtl();
            return;
        }
        #[cfg(feature = "pluto")]
        if self.pluto_selected {
            self.start_pluto();
            return;
        }
        #[cfg(all(windows, feature = "uhd"))]
        if self.uhd_selected {
            self.start_uhd();
            return;
        }
        #[cfg(feature = "hackrf")]
        self.start_radio();
    }
    fn poll_overview(&mut self, ctx: &egui::Context) {
        if !self.overview.busy {
            return;
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(120));
        let done = self
            .overview
            .shared
            .lock()
            .ok()
            .map(|s| s.done)
            .unwrap_or(false);
        if done {
            self.overview.busy = false;
            let restart = self.overview.restart;
            self.overview.restart = false;
            self.restart_selected_overview(restart);
        }
    }
    fn show_overview(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new("Wideband overview").strong());
            ui.add_enabled_ui(!self.overview.busy, |ui| {
                let previous_scope = self.overview.scope;
                egui::ComboBox::from_id_salt("overview_scope")
                    .selected_text(match self.overview.scope {
                        0 => "Full device",
                        1 => "±250 MHz",
                        3 => "Ku low band",
                        4 => "Ku high band",
                        _ => "Custom",
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.overview.scope, 0, "Full device");
                        ui.selectable_value(&mut self.overview.scope, 1, "±250 MHz");
                        ui.selectable_value(&mut self.overview.scope, 3, "Ku low band")
                            .on_hover_text("10.70–11.70 GHz: needs the LNB's 9.75 GHz LO");
                        ui.selectable_value(&mut self.overview.scope, 4, "Ku high band")
                            .on_hover_text(
                                "11.70–12.75 GHz: needs the LNB's 10.6 GHz LO (or a 9.75 GHz \
                                 LO and a radio that tunes to 3 GHz)",
                            );
                        ui.selectable_value(&mut self.overview.scope, 2, "Custom");
                    });
                // Switching to a preset updates the editable bounds immediately.
                // Switching to Custom retains the currently displayed bounds.
                if previous_scope != self.overview.scope
                    && let Some((lo, hi)) = self.overview_preset(self.overview.scope)
                {
                    self.overview.custom_lo = lo / 1e6;
                    self.overview.custom_hi = hi / 1e6;
                }
                ui.label("Start");
                let start_changed = ui
                    .add(
                        egui::DragValue::new(&mut self.overview.custom_lo)
                            .speed(0.1)
                            .range(0.0..=f64::MAX)
                            .fixed_decimals(3)
                            .suffix(" MHz"),
                    )
                    .on_hover_text("Sweep start frequency in MHz; edit to select Custom range")
                    .changed();
                ui.label("Stop");
                let stop_changed = ui
                    .add(
                        egui::DragValue::new(&mut self.overview.custom_hi)
                            .speed(0.1)
                            .range(0.0..=f64::MAX)
                            .fixed_decimals(3)
                            .suffix(" MHz"),
                    )
                    .on_hover_text("Sweep stop frequency in MHz; edit to select Custom range")
                    .changed();
                if start_changed || stop_changed {
                    self.overview.scope = 2;
                }
            });
            if ui
                .add_enabled(!self.overview.busy, egui::Button::new("⟳ Sweep"))
                .clicked()
            {
                self.start_overview();
            }
            if self.overview.busy {
                let value = self
                    .overview
                    .shared
                    .lock()
                    .ok()
                    .map(|s| s.progress)
                    .unwrap_or(0.0);
                ui.add(egui::ProgressBar::new(value).desired_width(130.0));
            }
            if let Ok(s) = self.overview.shared.lock()
                && !s.error.is_empty()
            {
                ui.colored_label(egui::Color32::LIGHT_RED, &s.error);
            }
        });
        let center = self.rf_center();
        let rate = self.sample_rate;
        if let Some(target) = sweep_overview::draw(ui, &mut self.overview, center, rate)
            && !self.overview.busy
        {
            self.set_rf_center(target);
        }
    }
}

impl App {
    fn persist_toolbars(&mut self) {
        if self.toolbar_saved_at.elapsed() < std::time::Duration::from_secs(2) {
            return;
        }
        self.toolbar_saved_at = std::time::Instant::now();
        let mut settings = self.streamreader.settings();
        settings.extend([
            (
                "toolbar.overview.visible".to_string(),
                (self.overview.visible as u8).to_string(),
            ),
            (
                "toolbar.overview.scope".to_string(),
                self.overview.scope.to_string(),
            ),
            (
                "toolbar.overview.lo".to_string(),
                self.overview.custom_lo.to_string(),
            ),
            (
                "toolbar.overview.hi".to_string(),
                self.overview.custom_hi.to_string(),
            ),
        ]);
        let current = crate::prefs::toolbar_settings();
        let cur: std::collections::BTreeMap<_, _> = current.into_iter().collect();
        let new: std::collections::BTreeMap<_, _> = settings.iter().cloned().collect();
        if new != cur {
            let _ = crate::prefs::save_toolbars(&settings);
        }
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // First, before anything reads a VFO's RF.
        self.sync_mirror();
        #[cfg(feature = "hackrf")]
        self.carry_vfos();
        self.sync_clock_ppm();
        self.poll_overview(ctx);
        self.persist_toolbars();
        // Recordings are named by the RF they hold (tuning + LO + trim).
        decsat_engine::rf::set_rf_center(self.rf_center());
        self.keep_session();
        self.log
            .observe(&self.vfos, &self.statuses, self.rf_center());
        let names: Vec<(VfoId, String)> = self
            .vfos
            .iter()
            .map(|v| (v.id, v.settings.name.clone()))
            .collect();
        let found = orbit::found(&names, &self.statuses);
        for f in &found {
            if !self
                .orbit_found
                .iter()
                .any(|o| (o.deg - f.deg).abs() < 0.05)
            {
                self.log
                    .note(&format!("{} signals {}", f.source, orbit::label(f.deg)));
            }
        }
        if !found.is_empty() {
            self.orbit_found = found;
        }
        self.log.follow_note(&self.note);
        if let Some(r) = self.snapshot.handle(ctx) {
            self.note = match r {
                Ok(p) => format!("Snapshot saved: {}", p.display()),
                Err(e) => format!("Snapshot not saved: {e}"),
            };
        }
        if ctx.input(|i| i.key_pressed(egui::Key::F12)) {
            let area = if ctx.input(|i| i.modifiers.shift) {
                snapshot::Area::Window
            } else {
                snapshot::Area::Band
            };
            self.take_snapshot(ctx, area);
        }
        if self.plan_keep
            && !self.plan.is_empty()
            && self.engine.is_some()
            && self.plan_keep_at.elapsed() >= std::time::Duration::from_secs(5)
        {
            self.plan_keep_at = std::time::Instant::now();
            self.align_to_plan(true);
        }
        // Files dropped on the window.
        // egui 0.36: a dropped file is a trait object; on native it has a path.
        let dropped = ctx.input(|i| {
            i.raw
                .dropped_files
                .first()
                .map(|f| f.path().to_path_buf())
                .filter(|p| !p.as_os_str().is_empty())
        });
        if let Some(p) = dropped {
            if tv::is_ts_file(&p) {
                self.play_ts_file(p);
            } else {
                self.open_file(p);
            }
        }

        if let Some(e) = &self.engine {
            self.front = e.front();
            // The rows first: a row's finer spectrum is put out before it.
            let rows = e.new_rows(self.last_seq);
            let mut finer: BTreeMap<_, _> = e.new_zoom_rows(self.last_seq).into_iter().collect();
            let mut new = Vec::with_capacity(rows.len());
            for (seq, row) in rows {
                new.push((row, finer.remove(&seq)));
                self.last_seq = seq;
            }
            // The rows come in bursts (a radio's buffer, a file's block):
            // the pacer lets them out evenly, see `row_pacer`.
            let rows_per_sec = match e {
                remote_panel::AnyEngine::Local(_) => self.opts.display_rows_per_sec,
                remote_panel::AnyEngine::Remote(_) => self.opts.rows_per_sec,
            };
            self.history.set_rows_per_sec(rows_per_sec as f32);
            let now = ctx.input(|i| i.time);
            let (due, slide) = self.row_pacer.frame(now, rows_per_sec, new);
            for (row, fine) in due {
                self.history.push_with(row, fine);
            }
            self.history.slide = slide;
            for v in &self.vfos {
                if let Some(s) = e.vfo_status(v.id) {
                    self.statuses.insert(v.id, s);
                }
            }
            // The survey: its carriers' VFOs looked at, the next started.
            let reqs = self
                .survey
                .tick(&self.statuses, &self.vfos, self.rf_center());
            self.apply_survey(reqs);
            // Claimed carriers: their decoder, once Identify has answered.
            let (updates, note) = self.auto_pick.tick(&self.statuses, &self.vfos);
            for (id, s) in updates {
                self.apply(Action::Update(id, s));
            }
            if let Some(n) = note {
                self.note = n;
            }
            // The CDM type-found model's DVB-S: on to the DVB-S decoder.
            let (updates, note) =
                auto_pick::dvbs_found(&self.statuses, &self.vfos, &self.survey.vfo_ids());
            for (id, s) in updates {
                self.apply(Action::Update(id, s));
            }
            if let Some(n) = note {
                self.note = n;
            }
            self.tone.tick(&self.vfos, &self.statuses);
            // What each VFO's carrier carries, learnt by its RF — only from
            // a status of the carrier it is on: one from before the VFO
            // moved (until its worker takes the move) is the last
            // carrier's, and was learnt onto each carrier a dragged VFO
            // crossed. Nor from one out of the span, given no signal.
            let centre = self.rf_center();
            if centre > 0.0 {
                for v in &self.vfos {
                    if let Some(st) = self.statuses.get(&v.id)
                        && st.vfo_offset_hz == v.settings.offset_hz
                        && !st.out_of_span
                    {
                        self.carrier_caps.learn(
                            centre + v.settings.offset_hz,
                            carrier_caps::Caps::of(&v.settings, st),
                        );
                    }
                }
            }
            // Move each VFO by the carrier drift its worker has followed —
            // only once the worker runs on the offset the GUI has, so the
            // move is recognised as its own and nothing restarts.
            let follows: Vec<(VfoId, decsat_engine::VfoSettings)> =
                self.vfos
                    .iter()
                    .filter_map(|v| {
                        let st = self.statuses.get(&v.id)?;
                        (st.follow_hz.abs() >= 1.0 && st.vfo_offset_hz == v.settings.offset_hz)
                            .then(|| {
                                let mut s = v.settings.clone();
                                s.offset_hz += st.follow_hz;
                                (v.id, s)
                            })
                    })
                    .collect();
            for (id, s) in follows {
                self.apply(Action::Update(id, s));
            }
            // Repaint at display rate while running: a row a frame.
            ctx.request_repaint_after(Duration::from_millis(16));
        }

        // Unattended: claim the carriers once the detector has settled — the
        // eight strongest that are not rough lumps, in frequency order.
        // (`--vfo-at` drops one VFO where asked instead.)
        // Unattended: the survey, once the detector has settled.
        // (1.6 s of rows.)
        let settled_rows = match &self.engine {
            Some(remote_panel::AnyEngine::Local(_)) => {
                (1.6 * self.opts.display_rows_per_sec) as u64
            }
            _ => 40,
        };
        if self.automation.survey && self.front.row_seq > settled_rows {
            self.automation.survey = false;
            self.survey.open = true;
            let reqs = self
                .survey
                .start_now(&self.front.carriers, self.rf_center());
            self.apply_survey(reqs);
        }
        if (self.automation.claim_carriers || !self.automation.vfo_at.is_empty())
            && !self.automation.claimed
            && self.front.row_seq > settled_rows
        {
            self.automation.claimed = true;
            let mut picks: Vec<_> = self
                .front
                .carriers
                .iter()
                .copied()
                .filter(|c| c.is_clean() && self.automation.vfo_at.is_empty())
                .collect();
            for (k, (at, bw)) in self.automation.vfo_at.clone().into_iter().enumerate() {
                // `--decoder a,b`: this VFO's, the last for any more.
                let decoder = self
                    .automation
                    .decoders
                    .get(k)
                    .or(self.automation.decoders.last())
                    .copied()
                    .unwrap_or(self.new_decoder);
                let mut s = decsat_engine::VfoSettings::new(self.next_name(), at, bw, decoder);
                s.wireshark = self.automation.wireshark.then_some(1);
                // Watched, not a screenshot: what it records goes where
                // the user's recordings go.
                if !self.automation.active() {
                    s.record_dir = prefs::output_dir();
                }
                self.apply(Action::Create(s));
            }
            picks.sort_by(|a, b| {
                b.snr_db
                    .partial_cmp(&a.snr_db)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            picks.truncate(8);
            picks.sort_by(|a, b| {
                a.center_hz
                    .partial_cmp(&b.center_hz)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            let all = self.front.carriers.clone();
            let rf = self.rf_center();
            for (k, c) in picks.into_iter().enumerate() {
                // `--decoder a,b`: this carrier's, the last for any more;
                // none given, the one the carrier is known to need, as a
                // click on its bracket takes.
                let half = c.bandwidth_hz / 2.0;
                let (known_decoder, known) = if rf > 0.0 {
                    self.carrier_caps.decoder_for(
                        rf + c.center_hz - half,
                        rf + c.center_hz + half,
                        self.new_decoder,
                    )
                } else {
                    (self.new_decoder, false)
                };
                let decoder = self
                    .automation
                    .decoders
                    .get(k)
                    .or(self.automation.decoders.last())
                    .copied()
                    .unwrap_or(known_decoder);
                let bw = if c.narrow {
                    c.fit_among(20e3, &all)
                } else {
                    c.vfo_bandwidth_among(&all)
                };
                // `--claim-auto`: as a click on its bracket, auto unless the
                // carrier is known.
                if self.automation.claim_auto && !known {
                    let mut s = decsat_engine::VfoSettings::new(
                        self.next_name(),
                        c.center_hz,
                        bw,
                        DecoderKind::Identify,
                    );
                    s.biss_key = self.automation.biss_key.clone().unwrap_or_default();
                    self.apply(Action::Claim(s));
                } else {
                    let mut s =
                        decsat_engine::VfoSettings::new(self.next_name(), c.center_hz, bw, decoder);
                    s.biss_key = self.automation.biss_key.clone().unwrap_or_default();
                    self.apply(Action::Create(s));
                }
            }
            let n = self.automation.select.unwrap_or(1).max(1);
            self.selected = self.vfos.get(n - 1).map(|v| v.id);
            if self.automation.ts_viewer
                && let Some(id) = self.selected
            {
                self.ts_viewer.open(id);
            }
            if self.automation.dns_viewer
                && let Some(id) = self.selected
            {
                self.dns_viewer.open(id);
            }
            if self.automation.radar_scope
                && let Some(id) = self.selected
            {
                self.radar_scope.open(id);
                if let Some(nm) = self.automation.radar_range {
                    self.radar_scope.set_range(nm);
                }
                if let Some(n) = self.automation.radar_track {
                    self.radar_scope.select(n);
                }
            }
        }
        if self.automation.play_audio
            && !self.automation.audio_started
            && let Some(id) = self.selected
            && let Some(a) = self
                .statuses
                .get(&id)
                .and_then(|st| st.fec.as_ref())
                .and_then(|f| f.gse.as_ref())
                .and_then(|g| g.audio.first())
        {
            self.automation.audio_started = true;
            let key = std::net::SocketAddr::new(a.group, a.port);
            self.apply(Action::PlayAudio(id, key, None));
        }
        if self.automation.watch
            && !self.automation.watch_started
            && self.automation.elapsed() >= self.automation.watch_after
            && let Some(id) = self.selected
            && self
                .statuses
                .get(&id)
                .and_then(|st| st.fec.as_ref())
                .and_then(|f| f.ts.as_ref())
                .is_some_and(|t| t.report.programmes.iter().any(|p| !p.streams.is_empty()))
        {
            self.automation.watch_started = true;
            self.apply(Action::Watch(id, None));
        }
        self.auto_play();
        self.remember_biss_keys();
        self.launch_pending_player();
        self.launch_pending_audio();
        self.automation.handle_screenshot(ctx);
        self.automation.tick(ctx);
        if self.automation.active() {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.beacon_scene = beacon_list::Scene::new(
            &self.beacon_marks,
            &self.satellite,
            self.beacon_window.sky(),
            self.rf_center(),
            &self.front.spectrum_db,
            self.band.span(),
        );
        egui::Panel::top("menubar").show(ui, |ui| self.menu_bar(ui));
        about::window(ui.ctx(), &mut self.about);
        #[cfg(all(windows, feature = "uhd"))]
        self.uhd_panel(ui.ctx());
        #[cfg(feature = "pluto")]
        self.pluto_panel(ui.ctx());
        #[cfg(all(windows, feature = "rtl"))]
        self.rtl_panel(ui.ctx());
        self.net_auto_rate();
        self.net_panel(ui.ctx());
        self.tick_sdrpp(ui.ctx());
        self.sdrpp_panel(ui.ctx());
        self.remote_window(ui.ctx());
        self.tick_remote();
        self.streamreader.show(ui);
        egui::Panel::top("freqbar").show(ui, |ui| self.freq_row(ui));
        egui::Panel::bottom("status").show(ui, |ui| self.status_bar(ui));
        if self.overview.visible {
            egui::Panel::top("wideband_overview").show(ui, |ui| self.show_overview(ui));
        }

        #[cfg(feature = "hackrf")]
        {
            let live = self.live.clone();
            match self
                .radio
                .show(ui.ctx(), live.as_ref(), &mut self.decimation)
            {
                Some(radio::RadioAction::Start) => self.start_radio(),
                Some(radio::RadioAction::Stop) => {
                    self.stop_source();
                    self.note = format!("{} stopped.", self.radio.device.short());
                }
                None => {}
            }
        }

        let mut actions = Vec::new();
        egui::Panel::right("side")
            .resizable(true)
            .default_size(400.0)
            .min_size(300.0)
            .show(ui, |ui| {
                let mut area = egui::ScrollArea::vertical();
                if let Some(px) = self.automation.panel_scroll {
                    area = area.vertical_scroll_offset(px);
                }
                area.show(ui, |ui| {
                    let inp = side_panel::SideInput {
                        vfos: &self.vfos,
                        statuses: &self.statuses,
                        selected: self.selected,
                        rf_center: self.rf_center(),
                        span: self.band.span(),
                        can_retune: self.can_retune(),
                        view_center: (self.band.lo + self.band.hi) / 2.0,
                        view_width: self.band.hi - self.band.lo,
                        next_name: self.next_name(),
                        have_source: self.engine.is_some(),
                        caps: &self.carrier_caps,
                        autoplay: self.tv_autoplay,
                    };
                    actions.extend(side_panel::show(ui, &inp, &mut self.new_decoder));
                });
            });

        // Where Bluetooth would leak in, were the source a HackRF tuned as it
        // is: live, its tuning; a file, the tuning its name gives.
        let bluetooth = if self.source_is_hackrf() {
            decsat_engine::bursty::bluetooth_offsets(self.hackrf_tuning(), self.sample_rate / 2.0)
        } else {
            Vec::new()
        };
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ui, |ui| {
                let tex = self.ring.update(ui.ctx(), &self.history);
                if let Some((lo, hi)) = self.automation.view {
                    (self.band.lo, self.band.hi) = (lo, hi);
                }
                let fine = self.fine.update(
                    ui.ctx(),
                    &self.history,
                    (self.band.lo, self.band.hi),
                    self.band.pixels as usize,
                );
                let inp = BandInput {
                    front: &self.front,
                    rf_center: self.rf_center(),
                    vfos: &self.vfos,
                    statuses: &self.statuses,
                    selected: self.selected,
                    waterfall: tex,
                    fine,
                    fine_zoom: matches!(self.engine, Some(remote_panel::AnyEngine::Local(_))),
                    levels: self.history.levels(),
                    new_decoder: self.new_decoder,
                    next_name: self.next_name(),
                    can_retune: self.can_retune(),
                    plan: &self.plan,
                    caps: &self.carrier_caps,
                    bluetooth: &bluetooth,
                    beacons: &self.beacon_scene,
                };
                self.snapshot.band_rect = Some(ui.max_rect());
                actions.extend(self.band.show(ui, &inp));
                // What is on screen, for the engine's finer spectrum of it.
                if let Some(e) = &self.engine {
                    e.set_view((self.band.pixels > 0).then_some((
                        self.band.lo,
                        self.band.hi,
                        self.band.pixels,
                    )));
                }
            });
        self.snapshot.overlay(ui.ctx());

        // The transmit panel; starting the HackRF takes it over from receive.
        let reqs = self.survey.show(
            ui.ctx(),
            &self.front.carriers,
            self.rf_center(),
            self.engine.is_some(),
            self.carrier_caps.count(),
        );
        self.apply_survey(reqs);
        let marks_was = self.beacon_marks.clone();
        let req = self
            .beacon_window
            .show(ui.ctx(), &mut self.beacon_marks, &self.satellite);
        if self.beacon_marks != marks_was {
            if self.beacon_marks == beacon_list::ALL {
                self.beacon_marks_before = marks_was;
            }
            prefs::set_beacon_marks(&self.beacon_marks);
        }
        if let Some(beacon_list::Request::Tune { rf_hz, name }) = req {
            self.tune_to_beacon(rf_hz, name);
        }
        if let Some(req) = self.tx.show(ui.ctx()) {
            match req {
                #[cfg(feature = "hackrf")]
                transmit::TxRequest::StartHackRf => {
                    if self.path.is_none()
                        && self.engine.is_some()
                        && self.live.as_ref().is_some_and(|l| l.is_hackrf())
                    {
                        self.stop_source();
                        self.note = "Receive stopped: the HackRF is transmitting \
                                     (it cannot do both). Start it again after."
                            .into();
                    }
                    self.tx.start_hackrf();
                }
            }
        }

        // The radar scope likewise.
        if let Some(id) = self.radar_scope.vfo {
            let name = self
                .vfos
                .iter()
                .find(|v| v.id == id)
                .map(|v| v.settings.name.clone());
            match name {
                Some(name) => {
                    let fec = self.statuses.get(&id).and_then(|st| st.fec.as_ref());
                    // Every other VFO's radar feed, for a VFO whose IP
                    // carries only a station's monitoring traffic.
                    // A carrier's RF: the band centre's (when known) plus
                    // its VFO's offset.
                    let centre = self.rf_center();
                    let rf_of = |v: &UiVfo| (centre > 0.0).then_some(centre + v.settings.offset_hz);
                    let feeds = self
                        .vfos
                        .iter()
                        .filter(|v| v.id != id)
                        .filter_map(|v| {
                            let r = self.statuses.get(&v.id)?.fec.as_ref()?.radar.as_ref()?;
                            Some((v.id, v.settings.name.clone(), r, rf_of(v)))
                        })
                        .collect();
                    let rf_hz = self.vfos.iter().find(|v| v.id == id).and_then(rf_of);
                    let radar = fec.and_then(|f| f.radar.as_ref());
                    // The stations: this VFO's own; and for a radar feed,
                    // any VFO's station known to be that radar (its
                    // SAC/SIC), shown beside its PPI.
                    let own_source = radar.and_then(|r| r.radar.source);
                    let stations = self
                        .vfos
                        .iter()
                        .filter_map(|v| {
                            let g = self.statuses.get(&v.id)?.fec.as_ref()?.gse.as_ref()?;
                            Some((v.id, g))
                        })
                        .flat_map(|(v, g)| g.radar_stations.iter().map(move |s| (v, s)))
                        .filter(|(v, s)| {
                            *v == id
                                || own_source
                                    .is_some_and(|src| radar_scope::station_radar(s) == Some(src))
                        })
                        .map(|(_, s)| s)
                        .collect();
                    let inp = radar_scope::ScopeInput {
                        radar,
                        stations,
                        feeds,
                        rf_hz,
                    };
                    self.radar_scope.show(ui.ctx(), &name, inp);
                }
                None => self.radar_scope.vfo = None, // the VFO was deleted
            }
        }

        // The TS analyser floats over everything, following its VFO.
        if let Some(id) = self.ts_viewer.vfo {
            let name = self
                .vfos
                .iter()
                .find(|v| v.id == id)
                .map(|v| v.settings.name.clone());
            match name {
                Some(name) => {
                    let ts = self
                        .statuses
                        .get(&id)
                        .and_then(|st| st.fec.as_ref())
                        .and_then(|f| f.ts.as_ref());
                    let key = self
                        .vfos
                        .iter()
                        .find(|v| v.id == id)
                        .map(|v| v.settings.biss_key.clone())
                        .unwrap_or_default();
                    match self.ts_viewer.show(ui.ctx(), &name, &key, ts) {
                        Some(ts_viewer::ViewerRequest::Key(k)) => self.set_biss_key(id, k),
                        Some(ts_viewer::ViewerRequest::Watch(n)) => {
                            actions.push(Action::Watch(id, Some(n)));
                        }
                        None => {}
                    }
                }
                None => self.ts_viewer.vfo = None, // the VFO was deleted
            }
        }

        // The DNS window, likewise.
        if let Some(id) = self.dns_viewer.vfo {
            match self.vfos.iter().find(|v| v.id == id) {
                Some(v) => {
                    let dns = self
                        .statuses
                        .get(&id)
                        .and_then(|st| st.fec.as_ref())
                        .and_then(|f| f.gse.as_ref())
                        .and_then(|g| g.dns.as_ref());
                    self.dns_viewer.show(ui.ctx(), &v.settings.name, dns);
                }
                None => self.dns_viewer.vfo = None, // the VFO was deleted
            }
        }

        // The player, likewise.
        if let Some(id) = self.tv.vfo {
            match self.vfos.iter().find(|v| v.id == id) {
                Some(v) => {
                    let (name, key) = (v.settings.name.clone(), v.settings.biss_key.clone());
                    let ts = self
                        .statuses
                        .get(&id)
                        .and_then(|st| st.fec.as_ref())
                        .and_then(|f| f.ts.as_ref());
                    match self.tv.show(ui.ctx(), &name, &key, ts) {
                        Some(tv::TvRequest::Close) => self.stop_tv(),
                        Some(tv::TvRequest::Play(p, a)) => self.start_tv(id, p, a),
                        Some(tv::TvRequest::Key(k)) => self.set_biss_key(id, k),
                        None => {}
                    }
                }
                None => self.tv.close(), // the VFO was deleted
            }
        } else if let Some(name) = self
            .tv
            .file
            .as_ref()
            .and_then(|f| f.path.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            && let Some(tv::TvRequest::Close) = self.tv.show(ui.ctx(), &name, "", None)
        {
            self.tv.close();
        }

        for a in actions {
            self.apply(a);
        }
    }
}

/// Auto play's view of one VFO's TS.
struct LockSeen {
    /// TS packets so far, and when that last changed.
    packets: u64,
    changed: std::time::Instant,
    /// Played (or passed over, the player being busy) this lock.
    played: bool,
}

/// No TS packets for this long: the VFO has lost its lock.
const LOCK_LOST: std::time::Duration = std::time::Duration::from_secs(3);
