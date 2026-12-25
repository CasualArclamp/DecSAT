// made by CasualArclamp
//! Ku-band beacons of the geostationary satellites all round the arc: a
//! list to tune to, and marks on the waterfall for the satellite the dish
//! is on. Positions are degrees east, west negative (30°W is -30).
//!
//! The figures are in `ku_beacons.csv` beside this file (embedded at build
//! time), one beacon a row: the operator's own published figure where one
//! exists, otherwise a community list's, marked unconfirmed. Beacons are
//! what ground stations point by, and operators publish them for that.

use std::sync::OnceLock;

use eframe::egui::{self, Color32, RichText};

/// One beacon.
#[derive(Debug, Clone, PartialEq)]
pub struct Beacon {
    pub mhz: f64,
    /// H, V, LHCP, RHCP (as published).
    pub pol: String,
    /// "CW", "telemetry" or "" (not stated).
    pub kind: String,
}

/// A satellite and its beacons.
#[derive(Debug, Clone, PartialEq)]
pub struct Satellite {
    pub name: String,
    /// Other names it goes by (matched against the toolbar's satellite).
    pub aliases: Vec<String>,
    pub position_e: f64,
    pub beacons: Vec<Beacon>,
    /// The operator published these (else a community list: unconfirmed).
    pub confirmed: bool,
    pub source: String,
    pub note: String,
}

impl Satellite {
    /// "166.0°E Intelsat 19", "30.0°W Hispasat 30W-6".
    pub fn title(&self) -> String {
        format!("{} {}", position_text(self.position_e), self.name)
    }

    /// Whether a dish under `sky` can see it; with no location set, every
    /// one counts.
    pub fn visible(&self, sky: Option<Sky>) -> bool {
        sky.is_none_or(|k| k.sees(self.position_e))
    }
}

/// Where the dish is and how much of the arc it is allowed to look at:
/// a satellite outside it is never marked by "every satellite", so a
/// beacon on the same frequency on the far side of the world cannot take a
/// line that belongs to one in view.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sky {
    /// Degrees north; `None` when only a longitude was given.
    pub lat: Option<f64>,
    /// Degrees east.
    pub lon: f64,
    /// Lowest elevation counted, degrees.
    pub min_el: f64,
    /// Furthest a satellite's azimuth may be from the meridian (due south
    /// in the northern hemisphere, due north in the southern), degrees;
    /// [`NO_AZ_LIMIT`] or more is no limit.
    pub max_az: f64,
}

/// A default elevation floor: below about 10° a dish looks through a lot
/// of atmosphere and usually at trees and roofs.
pub const DEFAULT_MIN_EL: f64 = 10.0;
/// A default azimuth limit: ±75° off the meridian keeps about ±40° to ±65°
/// of longitude either side at mid latitudes — every satellite a fixed
/// dish there is likely to be on, and none from the other side of the
/// world.
pub const DEFAULT_MAX_AZ: f64 = 75.0;
/// An azimuth limit this wide limits nothing (every satellite above the
/// horizon is within 90° of the meridian).
pub const NO_AZ_LIMIT: f64 = 90.0;
/// The latitude assumed for the azimuth limit when only a longitude is
/// given, and the least used near the equator: there every satellite but
/// the one overhead is due east or due west, so azimuth says nothing about
/// how far round the arc it is, and the limit would shrink to a few degrees
/// of longitude. Measured at 15° instead it still allows about ±45°.
const AZ_LAT_FLOOR: f64 = 15.0;
const LON_ONLY_LAT: f64 = 35.0;

impl Sky {
    /// (elevation, azimuth from north) of a satellite at `sat_lon`, both in
    /// degrees, at the latitude given or [`LON_ONLY_LAT`].
    pub fn look(&self, sat_lon: f64) -> (f64, f64) {
        let lat = self.lat.unwrap_or(LON_ONLY_LAT);
        (
            elevation(lat, self.lon, sat_lon),
            azimuth(lat, self.lon, sat_lon),
        )
    }

    /// Whether a satellite at `sat_lon` is within the limits.
    pub fn sees(&self, sat_lon: f64) -> bool {
        let (el, _) = self.look(sat_lon);
        if el < self.min_el {
            return false;
        }
        if self.max_az >= NO_AZ_LIMIT {
            return true;
        }
        // Measured at least AZ_LAT_FLOOR from the equator (see there); the
        // hemisphere does not matter, the angle off the meridian is the
        // same either side.
        let lat = self.lat.unwrap_or(LON_ONLY_LAT).abs().max(AZ_LAT_FLOOR);
        let az = azimuth(lat, self.lon, sat_lon);
        (az - 180.0).abs() <= self.max_az
    }
}

/// The azimuth in degrees from true north (0–360, clockwise) of a
/// geostationary satellite at `sat_lon` from (`lat`, `lon`): the
/// great-circle bearing to the sub-satellite point,
/// atan2(sin Δlon, −sin(lat)·cos Δlon) — the satellite lies in the plane
/// through the site, the Earth's centre and that point.
pub fn azimuth(lat: f64, lon: f64, sat_lon: f64) -> f64 {
    // `rem_euclid` keeps Δlon signed the short way round in −180..180.
    let d = ((sat_lon - lon + 180.0).rem_euclid(360.0) - 180.0).to_radians();
    let phi = lat.to_radians();
    d.sin()
        .atan2(-phi.sin() * d.cos())
        .to_degrees()
        .rem_euclid(360.0)
}

/// "166.0°E", "30.0°W" (0° and 180° are written east).
pub fn position_text(position_e: f64) -> String {
    if position_e < 0.0 {
        format!("{:.1}°W", -position_e)
    } else {
        format!("{position_e:.1}°E")
    }
}

/// Degrees between two longitudes the short way round (179°E to 179°W
/// is 2°, not 358°).
fn lon_gap(a: f64, b: f64) -> f64 {
    let d = (a - b).rem_euclid(360.0);
    d.min(360.0 - d)
}

/// The elevation in degrees of a geostationary satellite at `sat_lon`
/// seen from (`lat`, `lon`), on a spherical Earth: the textbook look
/// angle. With γ the angle at the Earth's centre between the site and the
/// sub-satellite point, cos γ = cos(lat)·cos(Δlon) and
/// tan(el) = (cos γ − Re/r) / sin γ, Re/r = 6378/42164.
pub fn elevation(lat: f64, lon: f64, sat_lon: f64) -> f64 {
    const RATIO: f64 = 6378.137 / 42_164.2;
    let cos_g = lat.to_radians().cos() * lon_gap(sat_lon, lon).to_radians().cos();
    let sin_g = (1.0 - cos_g * cos_g).max(0.0).sqrt();
    (cos_g - RATIO).atan2(sin_g).to_degrees()
}

/// "-27.47, 153.03" or "27.47S 153.03E" into (latitude, longitude), north
/// and east positive; a single number ("153.03", "0.12W") is a longitude
/// alone. `None` if it is not that, in range.
pub fn parse_site(text: &str) -> Option<(Option<f64>, f64)> {
    let parts: Vec<&str> = text
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|p| !p.is_empty())
        .collect();
    // A trailing hemisphere letter sets the sign: `strip_suffix` hands back
    // the number without it, or `None` if it is not there.
    let signed = |p: &str, neg: [char; 2], pos: [char; 2]| -> Option<f64> {
        let p = p.trim_end_matches('°');
        let (num, sign) = match (p.strip_suffix(neg), p.strip_suffix(pos)) {
            (Some(n), _) => (n, -1.0),
            (_, Some(n)) => (n, 1.0),
            _ => (p, 1.0),
        };
        num.trim_end_matches('°')
            .parse::<f64>()
            .ok()
            .map(|v| sign * v)
    };
    let (lat, lon) = match parts.as_slice() {
        [b] => (None, signed(b, ['W', 'w'], ['E', 'e'])?),
        [a, b] => (
            Some(signed(a, ['S', 's'], ['N', 'n'])?),
            signed(b, ['W', 'w'], ['E', 'e'])?,
        ),
        _ => return None,
    };
    (lat.is_none_or(|l| (-90.0..=90.0).contains(&l)) && (-180.0..=180.0).contains(&lon))
        .then_some((lat, lon))
}

/// The list, parsed once from the embedded CSV.
pub fn catalogue() -> &'static [Satellite] {
    static LIST: OnceLock<Vec<Satellite>> = OnceLock::new();
    LIST.get_or_init(|| parse(include_str!("ku_beacons.csv")))
}

/// Parse the CSV: `position_e,satellite,aliases,mhz,pol,kind,confirmed,
/// source,note` (the note may hold commas: it takes the rest of the line).
/// Rows of one satellite gather into one entry, in the file's order; a row
/// with no frequency lists a satellite whose beacons were not found.
fn parse(text: &str) -> Vec<Satellite> {
    let mut out: Vec<Satellite> = Vec::new();
    for line in text.lines().skip(1) {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let f: Vec<&str> = line.splitn(9, ',').map(str::trim).collect();
        if f.len() < 8 {
            continue;
        }
        let Ok(position_e) = f[0].parse::<f64>() else {
            continue;
        };
        let name = f[1].to_string();
        let i = match out
            .iter()
            .position(|s| s.name == name && (s.position_e - position_e).abs() < 0.05)
        {
            Some(i) => i,
            None => {
                out.push(Satellite {
                    name,
                    aliases: f[2]
                        .split(';')
                        .map(str::trim)
                        .filter(|a| !a.is_empty())
                        .map(String::from)
                        .collect(),
                    position_e,
                    beacons: Vec::new(),
                    confirmed: f[6] == "1",
                    source: f[7].to_string(),
                    note: f.get(8).map_or(String::new(), |n| n.to_string()),
                });
                out.len() - 1
            }
        };
        if let Ok(mhz) = f[3].parse::<f64>() {
            out[i].beacons.push(Beacon {
                mhz,
                pol: f[4].to_string(),
                kind: f[5].to_string(),
            });
        }
    }
    out.sort_by(|a, b| a.position_e.total_cmp(&b.position_e));
    out
}

/// Letters and digits only, lower case: "Intelsat-19" ~ "intelsat19".
fn squash(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// The satellites a toolbar satellite name means: by name or alias, or —
/// for a name that is a position ("160", "166E", "169.0°E") — every one
/// within 0.6° of it (co-located satellites are all in the beam).
pub fn guess(choice: &str) -> Vec<&'static Satellite> {
    let c = choice.trim();
    if c.is_empty() {
        return Vec::new();
    }
    // "30W" is -30; "166", "166E" and "166.0°E" are 166.
    let west = c.ends_with(['W', 'w']);
    let digits: String = c
        .trim_end_matches(['E', 'e', 'W', 'w', '°', ' '])
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect();
    if let Ok(pos) = digits.parse::<f64>() {
        let pos = if west { -pos } else { pos };
        return catalogue()
            .iter()
            .filter(|s| lon_gap(s.position_e, pos) <= 0.6)
            .collect();
    }
    let want = squash(c);
    catalogue()
        .iter()
        .filter(|s| squash(&s.name) == want || s.aliases.iter().any(|a| squash(a) == want))
        .collect()
}

/// The marks setting that marks every satellite's beacons at once: point
/// the dish, and the lines that turn up under the marks say where it is.
pub const ALL: &str = "all";
/// [`ALL`] as the window's list shows it.
const EVERY: &str = "every satellite";
/// What marking them all does.
pub const ALL_TIP: &str = "Mark every satellite's beacons on the waterfall (every one above the \
     dish's limits, when the Beacons window has your location), to find a satellite: a beacon with a line under it is marked bright, one without dim, and the \
     satellite whose beacons have the lines is named beside the All beacons button. Most \
     satellites keep a beacon at 12.20–12.26 or 12.75 GHz; set the LNB's polarisation to \
     the beacon's.";

/// One beacon marked on the waterfall.
#[derive(Debug, Clone, PartialEq)]
pub struct Mark {
    pub rf_hz: f64,
    /// Beside the tick: "beacon Intelsat 19 V", or with every satellite's
    /// beacons marked, just "Intelsat 19 V".
    pub label: String,
    /// Under the pointer: the satellite, frequency, kind and source.
    pub detail: String,
    /// The satellite's place in [`catalogue`].
    pub sat: usize,
    /// As published; a satellite's beacons on one frequency are one mark
    /// ("H/V").
    pub pol: String,
}

/// What the waterfall marks for the satellites chosen — `marks`: "auto"
/// (from the toolbar's satellite), "none", [`ALL`], or a satellite's title.
/// [`ALL`] is every satellite `sky` allows, or every one in the list with
/// no location set.
pub fn marks(marks: &str, toolbar_satellite: &str, sky: Option<Sky>) -> Vec<Mark> {
    let list = catalogue();
    let chosen: Vec<usize> = match marks {
        "none" => Vec::new(),
        ALL => (0..list.len()).filter(|&i| list[i].visible(sky)).collect(),
        "auto" | "" => {
            let guessed = guess(toolbar_satellite);
            // `ptr::eq` compares addresses: `guess` hands back references
            // into the same list, so this finds each one's place.
            (0..list.len())
                .filter(|&i| guessed.iter().any(|g| std::ptr::eq(*g, &list[i])))
                .collect()
        }
        t => (0..list.len()).filter(|&i| list[i].title() == t).collect(),
    };
    let all = marks == ALL;
    let mut out = Vec::new();
    for i in chosen {
        let s = &list[i];
        // (MHz, polarisations, kinds) — one entry a frequency, the blanks
        // (not published) left out.
        let mut freqs: Vec<(f64, Vec<&str>, Vec<&str>)> = Vec::new();
        for b in &s.beacons {
            let j = match freqs.iter().position(|f| f.0 == b.mhz) {
                Some(j) => j,
                None => {
                    freqs.push((b.mhz, Vec::new(), Vec::new()));
                    freqs.len() - 1
                }
            };
            let f = &mut freqs[j];
            if !b.pol.is_empty() && !f.1.contains(&b.pol.as_str()) {
                f.1.push(&b.pol);
            }
            if !b.kind.is_empty() && !f.2.contains(&b.kind.as_str()) {
                f.2.push(&b.kind);
            }
        }
        for (mhz, pols, kinds) in freqs {
            let pol = pols.join("/");
            let label = if all {
                format!("{} {pol}", s.name)
            } else {
                format!(
                    "beacon {} {pol}{}",
                    s.name,
                    if s.confirmed { "" } else { " (unconfirmed)" }
                )
            };
            let mut what = format!("{mhz} MHz");
            for part in [pol.clone(), kinds.join("/")] {
                if !part.is_empty() {
                    what.push_str(&format!(" · {part}"));
                }
            }
            let source = if s.confirmed {
                format!("the operator's figure ({})", s.source)
            } else {
                format!("unconfirmed: a community list's figure ({})", s.source)
            };
            out.push(Mark {
                rf_hz: mhz * 1e6,
                label: label.split_whitespace().collect::<Vec<_>>().join(" "),
                detail: format!("{}\n{what}\n{source}", s.title()),
                sat: i,
                pol,
            });
        }
    }
    out
}

/// How far a beacon's line may sit from its listed frequency: the LNB's
/// error left after the trim, and lists rounded to 0.5 MHz or so (IS-19's
/// 12253.5 MHz beacon showed at 12253.468 through Rory's LNB).
pub const LINE_TOL_HZ: f64 = 100e3;
/// A line stands this far over the spectrum's median around it…
const LINE_OVER_FLOOR_DB: f32 = 6.0;
/// …and this far over its own skirts 15–30 kHz out (a carrier's flat top
/// rises over the floor too, but has no skirts below it).
const LINE_OVER_SKIRT_DB: f32 = 3.0;

/// Whether the spectrum (dB, FFT-shifted, `span_hz` wide) shows a beacon's
/// line near `off_hz` from its centre, and where (its offset): the highest
/// bin within [`LINE_TOL_HZ`], tested against the median for ±250 kHz
/// round it and its skirts. A beacon is a CW line, or a residual carrier
/// with its telemetry sidebands further out (48 kHz and up on the ones
/// decoded so far), so both tests hold. `None` near the span's edges, where
/// the front end's filter rolls the floor off, and with no spectrum;
/// `Some(None)` where no line stands out.
pub fn line_at(spectrum_db: &[f32], span_hz: f64, off_hz: f64) -> Option<Option<f64>> {
    let n = spectrum_db.len();
    if n < 64 || span_hz <= 0.0 || off_hz.abs() > 0.45 * span_hz {
        return None;
    }
    let bin_hz = span_hz / n as f64;
    // At least `min` bins: a coarse FFT still looks a few bins about.
    let bins = |hz: f64, min: isize| ((hz / bin_hz).ceil() as isize).max(min);
    let at = |i: isize| spectrum_db[i.clamp(0, n as isize - 1) as usize];
    let k = ((off_hz / span_hz + 0.5) * n as f64).floor() as isize;
    let tol = bins(LINE_TOL_HZ, 2);
    let (kp, peak) = (k - tol..=k + tol)
        .map(|i| (i, at(i)))
        .max_by(|a, b| a.1.total_cmp(&b.1))?;
    let w = bins(250e3, 16);
    let mut around: Vec<f32> = (kp - w..=kp + w).map(at).collect();
    around.sort_by(f32::total_cmp);
    let floor = around[around.len() / 2];
    let (r0, r1) = (bins(15e3, 2), bins(30e3, 4));
    let r1 = r1.max(r0 + 2);
    let skirt =
        (r0..=r1).map(|d| at(kp - d) + at(kp + d)).sum::<f32>() / (2 * (r1 - r0 + 1)) as f32;
    let line = peak - floor >= LINE_OVER_FLOOR_DB && peak - skirt >= LINE_OVER_SKIRT_DB;
    // The bin's centre.
    Some(line.then_some(((kp as f64 + 0.5) / n as f64 - 0.5) * span_hz))
}

/// A satellite the lines in view point to.
#[derive(Debug, Clone, PartialEq)]
pub struct Match {
    /// Its place in [`catalogue`].
    pub sat: usize,
    /// Its beacons in view with a line under them…
    pub seen: usize,
    /// …of its beacons in view that a linear LNB sees with those.
    pub of: usize,
}

/// Whether one LNB setting sees both polarisations: the same, either not
/// published, or either circular (a linear LNB sees circular at −3 dB
/// whichever way it is turned). Merged marks ("H/V") match on any part.
fn pols_meet(a: &str, b: &str) -> bool {
    let one = |p: &str, q: &str| {
        p == q || p.is_empty() || q.is_empty() || p.ends_with("CP") || q.ends_with("CP")
    };
    a.split('/').any(|p| b.split('/').any(|q| one(p, q)))
}

/// The satellites whose beacons have lines under them, the likeliest
/// first: each scores its beacons with a line less half the ones without,
/// counting only the ones a linear LNB sees together with those that have
/// (the dish's other polarisation is dark). Satellites at one frequency
/// share a line, so the one with more beacons heard wins.
pub fn rank(marks: &[Mark], heard: &[Option<bool>]) -> Vec<Match> {
    let mut sats: Vec<usize> = marks.iter().map(|m| m.sat).collect();
    sats.sort_unstable();
    sats.dedup();
    let mut out: Vec<(f32, Match)> = Vec::new();
    for sat in sats {
        let mine: Vec<(&Mark, bool)> = marks
            .iter()
            .zip(heard)
            .filter(|(m, _)| m.sat == sat)
            .filter_map(|(m, h)| h.map(|h| (m, h)))
            .collect();
        let lit: Vec<&str> = mine
            .iter()
            .filter(|(_, h)| *h)
            .map(|(m, _)| m.pol.as_str())
            .collect();
        if lit.is_empty() {
            continue;
        }
        let of = mine
            .iter()
            .filter(|(m, _)| lit.iter().any(|p| pols_meet(&m.pol, p)))
            .count();
        let seen = lit.len();
        let score = seen as f32 - 0.5 * (of - seen) as f32;
        out.push((score, Match { sat, seen, of }));
    }
    out.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.seen.cmp(&a.1.seen)));
    out.into_iter().map(|(_, m)| m).collect()
}

/// The beacons marked on the waterfall, which have a line under them, and
/// the satellites those lines point to — worked out once a frame for the
/// waterfall and the toolbar.
#[derive(Debug, Default, Clone)]
pub struct Scene {
    pub marks: Vec<Mark>,
    /// One per mark: a line there, none, or out of the span.
    pub heard: Vec<Option<bool>>,
    pub ranked: Vec<Match>,
}

impl Scene {
    /// `rf_center` is the span's centre (0 when unknown: nothing is
    /// looked for), `spectrum_db` the front end's spectrum `span_hz` wide.
    pub fn new(
        marks_choice: &str,
        toolbar_satellite: &str,
        sky: Option<Sky>,
        rf_center: f64,
        spectrum_db: &[f32],
        span_hz: f64,
    ) -> Self {
        let marks = marks(marks_choice, toolbar_satellite, sky);
        // A line counts for the beacons listed nearest it only: 172B's
        // line at 12250.0986 MHz is its 12250.1, not a neighbour's 12250.0
        // (still within reach of the LNB's error).
        let heard: Vec<Option<bool>> = marks
            .iter()
            .map(|m| {
                let found = (rf_center > 0.0)
                    .then(|| line_at(spectrum_db, span_hz, m.rf_hz - rf_center))
                    .flatten()?;
                Some(found.is_some_and(|off| {
                    let rf = rf_center + off;
                    let mine = (rf - m.rf_hz).abs();
                    marks.iter().all(|o| (rf - o.rf_hz).abs() > mine - 1.0)
                }))
            })
            .collect();
        let ranked = rank(&marks, &heard);
        Scene {
            marks,
            heard,
            ranked,
        }
    }

    /// How many marks are in the span.
    pub fn in_view(&self) -> usize {
        self.heard.iter().filter(|h| h.is_some()).count()
    }
}

/// A request from the window.
pub enum Request {
    /// Put a beacon-decoder VFO on this beacon (retuning a live radio to it).
    Tune { rf_hz: f64, name: String },
}

/// The Beacons window.
#[derive(Default)]
pub struct BeaconWindow {
    pub open: bool,
    filter: String,
    /// My location as typed ("-27.47, 153.03", or a longitude alone),
    /// kept in the prefs.
    site_text: String,
    /// The lowest elevation counted and the furthest azimuth off the
    /// meridian, degrees (kept in the prefs).
    min_el: f64,
    max_az: f64,
    /// List every satellite, not only the ones within the limits.
    show_all: bool,
}

impl BeaconWindow {
    /// With my location and the limits from the prefs.
    pub fn new() -> Self {
        let (min_el, max_az) = crate::prefs::beacon_limits(DEFAULT_MIN_EL, DEFAULT_MAX_AZ);
        BeaconWindow {
            site_text: crate::prefs::beacon_site(),
            min_el,
            max_az,
            ..Default::default()
        }
    }

    /// The dish's location and limits, if a location is set and parses.
    pub fn sky(&self) -> Option<Sky> {
        let (lat, lon) = parse_site(&self.site_text)?;
        Some(Sky {
            lat,
            lon,
            min_el: self.min_el,
            max_az: self.max_az,
        })
    }

    /// Draw it; `marks_choice` is the waterfall marks setting (changed
    /// here), `toolbar_satellite` what the toolbar's satellite is called.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        marks_choice: &mut String,
        toolbar_satellite: &str,
    ) -> Option<Request> {
        if !self.open {
            return None;
        }
        let mut req = None;
        let mut open = self.open;
        egui::Window::new("Ku-band beacons")
            .open(&mut open)
            .default_width(620.0)
            .default_height(520.0)
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(
                        "Click a frequency to tune there and put a beacon-decoder VFO on it. \
                         Set the dish's polarisation to match (H/V); the LNB's LO and the trim \
                         come from the toolbar.",
                    )
                    .weak(),
                );
                ui.horizontal(|ui| {
                    ui.label("Find");
                    ui.text_edit_singleline(&mut self.filter);
                    ui.separator();
                    ui.label("Mark on the waterfall");
                    let guessed = guess(toolbar_satellite);
                    let auto = match guessed.as_slice() {
                        [] => "auto (no match)".to_string(),
                        [s] => format!("auto ({})", s.name),
                        many => format!(
                            "auto ({} at {})",
                            many.len(),
                            position_text(many[0].position_e)
                        ),
                    };
                    let shown = match marks_choice.as_str() {
                        "" | "auto" => auto.clone(),
                        "none" => "none".into(),
                        ALL => EVERY.into(),
                        t => t.to_string(),
                    };
                    egui::ComboBox::from_id_salt("beacon_marks")
                        .selected_text(shown)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(marks_choice, "auto".to_string(), auto);
                            ui.selectable_value(marks_choice, ALL.to_string(), EVERY)
                                .on_hover_text(ALL_TIP);
                            ui.selectable_value(marks_choice, "none".to_string(), "none");
                            for s in catalogue() {
                                ui.selectable_value(marks_choice, s.title(), s.title());
                            }
                        })
                        .response
                        .on_hover_text(
                            "Whose beacons are marked on the waterfall: auto picks them from \
                             the toolbar's satellite (its name, or a position such as 166E)",
                        );
                });
                ui.horizontal(|ui| {
                    ui.label("My location");
                    let edit = ui
                        .add(
                            egui::TextEdit::singleline(&mut self.site_text)
                                .hint_text("lat, lon  or my longitude")
                                .desired_width(160.0),
                        )
                        .on_hover_text(
                            "Your latitude and longitude (south and west negative, or with \
                             N/S/E/W), e.g. -27.47, 153.03 — or just your longitude, e.g. \
                             153 or 0.12W. With it the list keeps to the satellites within \
                             the limits beside, with their elevation and azimuth, and \
                             \"every satellite\" marks only those, so a beacon on the same \
                             frequency on the far side of the world is never matched. Left \
                             empty, the whole arc.",
                        );
                    if edit.changed() && (self.site_text.trim().is_empty() || self.sky().is_some())
                    {
                        crate::prefs::set_beacon_site(self.site_text.trim());
                    }
                    let mut limits = false;
                    ui.label("min el");
                    limits |= ui
                        .add(
                            egui::DragValue::new(&mut self.min_el)
                                .range(0.0..=60.0)
                                .speed(0.5)
                                .suffix("°"),
                        )
                        .on_hover_text("The lowest elevation counted")
                        .changed();
                    ui.label("max az ±");
                    limits |= ui
                        .add(
                            egui::DragValue::new(&mut self.max_az)
                                .range(10.0..=NO_AZ_LIMIT)
                                .speed(0.5)
                                // Shown as "off" at 90°; typed back as a
                                // number, with or without the degree sign.
                                .custom_formatter(|v, _| {
                                    if v >= NO_AZ_LIMIT {
                                        "off".into()
                                    } else {
                                        format!("{v:.0}°")
                                    }
                                })
                                .custom_parser(|t| {
                                    let t = t.trim().trim_end_matches('°');
                                    if t.eq_ignore_ascii_case("off") {
                                        Some(NO_AZ_LIMIT)
                                    } else {
                                        t.parse().ok()
                                    }
                                }),
                        )
                        .on_hover_text(
                            "How far the satellite's azimuth may be from due south (due \
                             north in the southern hemisphere); 90° is no limit. Near the \
                             equator, where every satellite is due east or west, it is taken \
                             as at 15° latitude, and with a longitude alone as at 35°.",
                        )
                        .changed();
                    if limits {
                        crate::prefs::set_beacon_limits(self.min_el, self.max_az);
                    }
                    if ui
                        .small_button("defaults")
                        .on_hover_text(format!(
                            "min el {DEFAULT_MIN_EL}°, max az ±{DEFAULT_MAX_AZ}°"
                        ))
                        .clicked()
                    {
                        (self.min_el, self.max_az) = (DEFAULT_MIN_EL, DEFAULT_MAX_AZ);
                        crate::prefs::set_beacon_limits(self.min_el, self.max_az);
                    }
                    match self.sky() {
                        Some(_) => {
                            ui.checkbox(&mut self.show_all, "list all");
                        }
                        None if !self.site_text.trim().is_empty() => {
                            ui.colored_label(Color32::from_rgb(240, 120, 80), "not a location");
                        }
                        None => {}
                    }
                });
                ui.separator();
                let want = self.filter.to_lowercase();
                let sky = self.sky();
                let shown: Vec<&Satellite> = catalogue()
                    .iter()
                    .filter(|s| self.show_all || s.visible(sky))
                    .collect();
                if sky.is_some() {
                    ui.label(
                        RichText::new(format!(
                            "{} of {} satellites within the limits",
                            catalogue().iter().filter(|s| s.visible(sky)).count(),
                            catalogue().len()
                        ))
                        .weak(),
                    );
                }
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for s in shown {
                        if !want.is_empty()
                            && !s.title().to_lowercase().contains(&want)
                            && !s.aliases.iter().any(|a| a.to_lowercase().contains(&want))
                        {
                            continue;
                        }
                        // One row a satellite: its name (a fixed column),
                        // its beacons as buttons, wrapping, and the source.
                        ui.horizontal_wrapped(|ui| {
                            let mut tip = format!("Source: {}", s.source);
                            if !s.aliases.is_empty() {
                                tip = format!("Also: {}\n{tip}", s.aliases.join(", "));
                            }
                            if !s.note.is_empty() {
                                tip.push_str(&format!("\n{}", s.note));
                            }
                            ui.add_sized(
                                [210.0, 18.0],
                                egui::Label::new(RichText::new(s.title()).strong()).truncate(),
                            )
                            .on_hover_text(tip);
                            if let Some(k) = sky {
                                let (el, az) = k.look(s.position_e);
                                let text = RichText::new(format!("el {el:.0}° az {az:.0}°"));
                                ui.label(if k.sees(s.position_e) {
                                    text
                                } else {
                                    text.weak()
                                })
                                .on_hover_text(
                                    if k.lat.is_some() {
                                        "Elevation and azimuth (from true north) from my location"
                                    } else {
                                        "Elevation and azimuth (from true north) as at 35° N, \
                                         with no latitude given"
                                    },
                                );
                            }
                            if s.confirmed {
                                ui.colored_label(Color32::from_rgb(110, 220, 110), "operator");
                            } else {
                                ui.colored_label(Color32::from_rgb(240, 200, 80), "unconfirmed")
                                    .on_hover_text(
                                        "From a community list, not the operator's own figures \
                                         (or no figures at all): check on the waterfall",
                                    );
                            }
                            if s.beacons.is_empty() {
                                ui.label(RichText::new("no Ku beacon published").weak());
                            }
                            for b in &s.beacons {
                                // 12253.5, 12201: as many decimals as given.
                                let text = format!("{} {}", b.mhz, b.pol);
                                let tip = match b.kind.as_str() {
                                    "" => "Tune here".to_string(),
                                    k => format!("{k} beacon — tune here"),
                                };
                                if ui.small_button(text.trim()).on_hover_text(tip).clicked() {
                                    req = Some(Request::Tune {
                                        rf_hz: b.mhz * 1e6,
                                        name: format!("{} beacon", s.name),
                                    });
                                }
                            }
                        });
                        ui.separator();
                    }
                });
            });
        self.open = open;
        req
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_guesses() {
        let csv = "position_e,satellite,aliases,mhz,pol,kind,confirmed,source,note\n\
                   166.0,Intelsat 19,IS-19;IS19,12253.5,V,telemetry,1,intelsat.com,a note, with a comma\n\
                   166.0,Intelsat 19,IS-19;IS19,12256.5,V,,1,intelsat.com,\n\
                   156.0,Optus D3,,12251.0,H,,0,satbeams,\n\
                   156.0,Optus C1,,,,,0,satbeams,not found\n";
        let list = parse(csv);
        assert_eq!(list.len(), 3);
        assert_eq!(list[2].name, "Intelsat 19");
        assert_eq!(list[2].beacons.len(), 2);
        assert_eq!(list[2].note, "a note, with a comma");
        assert!(
            list.iter()
                .any(|s| s.name == "Optus C1" && s.beacons.is_empty())
        );
        assert_eq!(squash("IS-19"), "is19");
    }

    #[test]
    fn west_positions_sites_and_elevations() {
        assert_eq!(position_text(-30.0), "30.0°W");
        assert_eq!(position_text(166.0), "166.0°E");
        assert!((lon_gap(179.5, -179.8) - 0.7).abs() < 1e-9);
        // Straight overhead on the equator: 90°; 81.3° of longitude away,
        // the horizon (arccos Re/r).
        assert!((elevation(0.0, 10.0, 10.0) - 90.0).abs() < 1e-6);
        assert!(elevation(0.0, 0.0, 81.0) > 0.0);
        assert!(elevation(0.0, 0.0, 82.0) < 0.0);
        // Brisbane to Intelsat 19 at 166°E: cos γ = cos 27.47°·cos 12.97°
        // = 0.8646, so el = atan((0.8646 − 0.1513) / 0.5024) = 54.8°.
        let el = elevation(-27.47, 153.03, 166.0);
        assert!((el - 54.8).abs() < 0.1, "{el}");
        assert_eq!(parse_site("-27.47, 153.03"), Some((Some(-27.47), 153.03)));
        assert_eq!(parse_site("27.47S 153.03E"), Some((Some(-27.47), 153.03)));
        assert_eq!(parse_site("51.5N, 0.12W"), Some((Some(51.5), -0.12)));
        assert_eq!(parse_site("0.12W"), Some((None, -0.12)));
        assert_eq!(parse_site("153"), Some((None, 153.0)));
        assert_eq!(parse_site("Brisbane"), None);
        assert_eq!(parse_site("95, 10"), None);
        assert_eq!(parse_site("190"), None);
    }

    #[test]
    fn azimuths_and_the_limits() {
        // Due south from the north, due north from the south.
        assert!((azimuth(51.5, 0.0, 0.0) - 180.0).abs() < 1e-9);
        assert!(azimuth(-27.5, 153.0, 153.0).abs() < 1e-9);
        // London to Astra 19.2°E: about 155° (east of south), and to
        // Hispasat 30°W 216° (180° + atan(tan 29.88° / sin 51.5°)). Brisbane
        // to Intelsat 19 at 166°E: a little east of north, about 26°.
        let a = azimuth(51.5, -0.12, 19.2);
        assert!((a - 155.0).abs() < 2.0, "{a}");
        let a = azimuth(51.5, -0.12, -30.0);
        assert!((a - 216.3).abs() < 0.1, "{a}");
        let a = azimuth(-27.47, 153.03, 166.0);
        assert!((a - 26.0).abs() < 2.0, "{a}");
        // Across the 180° line: from Fiji (178°E) 175°W is east.
        assert!(azimuth(-18.0, 178.0, -175.0) < 90.0);

        let sky = |lat, lon| Sky {
            lat,
            lon,
            min_el: DEFAULT_MIN_EL,
            max_az: DEFAULT_MAX_AZ,
        };
        // From Brisbane, the Pacific and Australian arc is in; Europe and
        // the Americas east of 150°W are not.
        let bne = sky(Some(-27.47), 153.03);
        assert!(bne.sees(166.0) && bne.sees(122.0) && bne.sees(-172.0));
        assert!(!bne.sees(19.2) && !bne.sees(-101.0) && !bne.sees(80.0));
        // From London, Europe and the Atlantic but not Asia or the
        // American west.
        let lon = sky(Some(51.5), -0.12);
        assert!(lon.sees(19.2) && lon.sees(-30.0) && lon.sees(42.0));
        assert!(!lon.sees(105.5) && !lon.sees(-101.0));
        // Near the equator the limit does not shrink to nothing.
        let sg = sky(Some(1.35), 103.8);
        assert!(sg.sees(146.0) && sg.sees(68.5) && !sg.sees(-30.0));
        // A longitude alone works.
        let lon_only = sky(None, 153.0);
        assert!(lon_only.sees(166.0) && !lon_only.sees(19.2));
        // No azimuth limit: the elevation floor alone.
        let open = Sky {
            max_az: NO_AZ_LIMIT,
            ..bne
        };
        assert!(open.sees(80.0) == (elevation(-27.47, 153.03, 80.0) >= DEFAULT_MIN_EL));
        // "every satellite" marks only those within the limits.
        let list = catalogue();
        let m = marks(ALL, "", Some(bne));
        assert!(!m.is_empty() && m.iter().all(|m| list[m.sat].visible(Some(bne))));
        assert!(m.len() < marks(ALL, "", None).len());
    }

    #[test]
    fn the_embedded_list_parses() {
        // Every row of the file parses into a satellite in the arc, every
        // beacon in the Ku downlink band.
        let list = catalogue();
        assert!(list.len() > 40, "{} satellites", list.len());
        assert!(
            list.iter()
                .all(|s| (-180.0..=180.0).contains(&s.position_e))
        );
        assert!(
            list.iter()
                .flat_map(|s| &s.beacons)
                .all(|b| (10_700.0..=12_750.0).contains(&b.mhz))
        );
    }

    #[test]
    fn the_toolbar_satellite_finds_its_beacons() {
        // By position (Rory's satellite "160"): everything at 160°E.
        let at160: Vec<&str> = guess("160").iter().map(|s| s.name.as_str()).collect();
        assert!(
            at160.contains(&"Koreasat 6") && at160.contains(&"MEASAT-3a"),
            "{at160:?}"
        );
        // By name or alias.
        let is19 = guess("Intelsat 19");
        assert_eq!(is19.len(), 1);
        assert!(is19[0].beacons.iter().any(|b| b.mhz == 12253.5));
        assert_eq!(guess("IS-19").len(), 1);
        assert!(guess("166E").iter().any(|s| s.name == "Intelsat 19"));
        let m = marks("auto", "Intelsat 19", None);
        assert!(m.iter().any(|m| (m.rf_hz - 12_253.5e6).abs() < 1.0));
        assert!(m.iter().all(|m| m.label.starts_with("beacon Intelsat 19")));
        assert!(marks("none", "Intelsat 19", None).is_empty());
    }

    #[test]
    fn all_marks_every_satellite_once_a_frequency() {
        let all = marks(ALL, "", None);
        let list = catalogue();
        // Every satellite with a beacon is marked…
        for (i, s) in list.iter().enumerate() {
            assert_eq!(
                all.iter().any(|m| m.sat == i),
                !s.beacons.is_empty(),
                "{}",
                s.name
            );
        }
        // …once a frequency: MEASAT-3a's 12200 H and V are one "H/V" mark.
        let measat: Vec<&Mark> = all
            .iter()
            .filter(|m| list[m.sat].name == "MEASAT-3a" && m.rf_hz == 12_200e6)
            .collect();
        assert_eq!(measat.len(), 1);
        assert_eq!(measat[0].pol, "H/V");
        assert_eq!(measat[0].label, "MEASAT-3a H/V");
        // No stray spaces where the polarisation is not published.
        assert!(
            all.iter()
                .all(|m| !m.label.contains("  ") && m.label == m.label.trim())
        );
    }

    /// A spectrum `span` wide of `n` bins at `floor` dB, with CW lines
    /// (offset Hz, dB over the floor).
    fn spectrum(n: usize, span: f64, floor: f32, lines: &[(f64, f32)]) -> Vec<f32> {
        let mut s = vec![floor; n];
        // A little ripple, so the median is not every bin.
        for (i, v) in s.iter_mut().enumerate() {
            *v += ((i * 7919) % 13) as f32 * 0.1;
        }
        for &(off, db) in lines {
            let k = ((off / span + 0.5) * n as f64).floor() as usize;
            s[k] += db;
        }
        s
    }

    #[test]
    fn a_line_is_found_near_its_beacon_and_a_carrier_is_not_one() {
        let (n, span) = (4096, 20e6);
        let bin = span / n as f64;
        let lit = |s: &[f32], off: f64| line_at(s, span, off).map(|l| l.is_some());
        // A line 32 kHz off the listed frequency (an LNB's error) counts,
        // and is found where it is.
        let s = spectrum(n, span, -60.0, &[(1.032e6, 20.0)]);
        let at = line_at(&s, span, 1.0e6).flatten().expect("a line");
        assert!((at - 1.032e6).abs() < bin, "{at}");
        // Nothing there; and past the span's edges, unknown.
        assert_eq!(lit(&s, -3.0e6), Some(false));
        assert_eq!(lit(&s, 9.5e6), None);
        assert_eq!(lit(&[], 0.0), None);
        // The flat top of a 400 kHz carrier stands over the floor but has
        // no skirts below it: not a line.
        let mut s = spectrum(n, span, -60.0, &[]);
        for (i, v) in s.iter_mut().enumerate() {
            let f = (i as f64 / n as f64 - 0.5) * span;
            if (f - 2.0e6).abs() < 200e3 {
                *v += 15.0;
            }
        }
        assert_eq!(lit(&s, 2.0e6), Some(false));
        // A line on that carrier's top is one.
        let k = ((2.05e6 / span + 0.5) * n as f64).floor() as usize;
        s[k] += 12.0;
        assert_eq!(lit(&s, 2.05e6 - 2.0 * bin), Some(true));
    }

    #[test]
    fn a_line_counts_for_the_beacon_listed_nearest_it() {
        // Eutelsat 172B's beacon line as Rory's LNB showed it, 12250.0986
        // MHz, in a 2 MHz span: it is 172B's 12250.1 (shared with Koreasat
        // 7), not JSAT-136E's 12250.0, though that is within reach too.
        let (n, span, centre) = (4096, 2e6, 12_250.0e6);
        let s = spectrum(n, span, -60.0, &[(98.6e3, 25.0)]);
        let scene = Scene::new(ALL, "", None, centre, &s, span);
        let list = catalogue();
        let heard = |name: &str, mhz: f64| {
            scene
                .marks
                .iter()
                .zip(&scene.heard)
                .find(|(m, _)| list[m.sat].name == name && m.rf_hz == mhz * 1e6)
                .and_then(|(_, h)| *h)
        };
        assert_eq!(heard("Eutelsat 172B", 12250.1), Some(true));
        assert_eq!(heard("JSAT-136E", 12250.0), Some(false));
        let top: Vec<&str> = scene
            .ranked
            .iter()
            .map(|m| list[m.sat].name.as_str())
            .collect();
        assert_eq!(top.len(), 2, "{top:?}");
        assert!(top.contains(&"Eutelsat 172B") && top.contains(&"Koreasat 7"));
    }

    #[test]
    fn the_satellite_with_most_beacons_lit_leads() {
        let mark = |sat: usize, mhz: f64, pol: &str| Mark {
            rf_hz: mhz * 1e6,
            label: String::new(),
            detail: String::new(),
            sat,
            pol: pol.to_string(),
        };
        // Satellite 0: four V beacons, all lit; satellite 1 shares one of
        // them; satellite 2: one H lit, one V dark (the other
        // polarisation: not held against it), one H dark; satellite 3:
        // nothing lit; satellite 4: out of view.
        let marks = vec![
            mark(0, 12253.5, "V"),
            mark(0, 12254.0, "V"),
            mark(0, 12256.0, "V"),
            mark(0, 12257.0, "V"),
            mark(1, 12253.5, ""),
            mark(2, 12250.0, "H"),
            mark(2, 12252.0, "V"),
            mark(2, 12255.0, "H"),
            mark(3, 12251.0, "H"),
            mark(4, 12750.0, "H"),
        ];
        let heard = [
            Some(true),
            Some(true),
            Some(true),
            Some(true),
            Some(true),
            Some(true),
            Some(false),
            Some(false),
            Some(false),
            None,
        ];
        let r = rank(&marks, &heard);
        assert_eq!(
            r,
            vec![
                Match {
                    sat: 0,
                    seen: 4,
                    of: 4
                },
                Match {
                    sat: 1,
                    seen: 1,
                    of: 1
                },
                Match {
                    sat: 2,
                    seen: 1,
                    of: 2
                },
            ]
        );
        assert!(pols_meet("H/V", "V") && pols_meet("RHCP", "H") && !pols_meet("H", "V"));
    }
}
