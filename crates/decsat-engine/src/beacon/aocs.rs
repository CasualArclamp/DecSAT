// made by CasualArclamp
//! Attitude and orbit words in the CCSDS telemetry of Eutelsat 172B (172°E,
//! Airbus, spacecraft 2DFh), as its 12250.1 MHz beacon sends them.
//!
//! No public description of this format exists. The layout is the work of
//! RobVK8FOES, from `ccsds_gui_decode.py` in ccsds_decoding_tools
//! (<https://github.com/RobVK8FOES/ccsds_decoding_tools>, MIT licence,
//! (c) 2026 RobVK8FOES); this module is a Rust version of its field
//! decoding and of its check of a burn against the orbit.
//!
//! A TM transfer frame of 596 bytes comes each second. Byte 7 is the page,
//! 0–27. Byte offsets count from the frame's first header byte:
//!
//! | page    | bytes          | word                                       |
//! |---------|----------------|--------------------------------------------|
//! | all     | 12–15          | on-board clock, seconds                    |
//! | all     | 18–19, 20–21   | two telecommand counters                   |
//! | all     | 470–471        | burn state (0077h: active)                 |
//! | all     | 486–487        | the same half a second later               |
//! | 0, 7, … | 124–135        | event register: code, a word, its clock    |
//! | 0, 4, … | 80–91          | attitude error about x, y, z, radians      |
//! | 0       | 170–181        | the Sun's direction in J2000               |
//! | 2       | 146–149        | semi-major axis, m                         |
//! | 2       | 150–157        | eccentricity vector (x, y)                 |
//! | 2       | 158–165        | inclination vector (x, y) in J2000, rad    |
//! | 2       | 166–169        | longitude, radians                         |
//! | 2       | 170–173        | the Earth's angle (sidereal time), radians |
//! | 2       | 210–221        | planned Δv east, north, radial, m/s        |
//! | 2       | 226–229        | planned burn duration, s                   |
//! | 12, 26  | 150–181 (f64)  | J2000 → body quaternion, w x y z           |
//! | 12, 26  | 222–253 (f64)  | the same for star tracker A                |
//! | 12, 26  | 262–293 (f64)  | the same for star tracker B                |
//! | 13, 27  | 142–325        | 15 star records                            |
//! | 13      | 332–335        | pitch rate, rad/s                          |
//! | 15      | 406–409        | the Sun's azimuth in the body frame, rad   |
//!
//! Floats are MIL-STD-1750A of 32 bits, but for the IEEE doubles marked
//! f64. The body frame is x east, y south, z to the Earth.
//!
//! Two reference frames meet here. The Sun, the quaternions and the
//! inclination vector are in J2000, but the Earth's angle on page 2 counts
//! from the equinox of the date. The precession between them was 0.34° in
//! right ascension and 0.15° in tilt in 2026, so [`precession`] comes
//! between. The script compares them as they are. A recording of
//! 2026-10-15 shows which is which: the Sun is where J2000 has it, the
//! Earth's angle is the sidereal time of the date, and the inclination
//! vector is 0.158° long, of which 0.149° is the tilt of the equator.
//!
//! The words the script leaves without a name (bytes 92–99, 104–115 on
//! pages 1, 5, …, 346, 382, 390, 398, 386–413 on page 0, 462–467, 472) are
//! not read here. The frame map can plot them.

use super::words::{WordType, from_1750a, to_1750a};
use decsat_modem::pcm::Counter;

/// A frame of this format, bytes.
pub const FRAME_BYTES: usize = 596;
/// Pages in the cycle.
pub const PAGES: u8 = 28;
/// The page number as a minor-frame counter, for the frame map.
pub const PAGE_COUNTER: Counter = Counter {
    byte: 7,
    mask: 0xFF,
    first: 0,
    modulus: Some(PAGES as u32),
    down: false,
};
/// The burn state while the thrusters fire.
const BURNING: u16 = 0x0077;
/// Star records in a page: their first bytes.
const STAR_RECORDS: [usize; 15] = [
    142, 154, 166, 178, 190, 204, 216, 228, 240, 252, 266, 278, 290, 302, 314,
];
/// The Earth's gravitational parameter, km³/s², and its turn, rad/s (WGS 84).
const MU: f64 = 398_600.441_8;
const EARTH_RATE: f64 = 7.292_115e-5;
/// Unix time at the on-board clock's zero: 2017-06-01, the day of the
/// launch. From a recording in which the clock read 295 767 000 at
/// 2026-10-15 08:54:26 UTC. It only dates the precession, 0.014° a year, so a
/// minute's error is nothing.
const CLOCK_ZERO: f64 = 1_496_287_466.0;
/// Unix time of J2000 (2000-01-01 12:00), and a Julian century, s.
const J2000: f64 = 946_728_000.0;
const CENTURY: f64 = 36_525.0 * 86_400.0;
/// How far from 1 a unit vector's or quaternion's length may be.
const NORM_SLACK: f64 = 0.01;

/// The orbit, as page 2 gives it.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Orbit {
    /// The on-board clock when it came.
    pub clock: u32,
    pub a_km: f64,
    pub ecc: [f64; 2],
    /// The inclination vector in J2000, radians.
    pub incl: [f64; 2],
    pub lon_rad: f64,
    pub earth_rad: f64,
}

impl Orbit {
    /// The satellite's right ascension from the equinox of the date,
    /// radians.
    fn ra(&self) -> f64 {
        self.lon_rad + self.earth_rad
    }

    /// The orbit's normal in J2000.
    fn pole(&self) -> [f64; 3] {
        normal([self.incl[1], -self.incl[0], 1.0])
    }

    /// The satellite's direction from the Earth's centre, in the frame of
    /// the date: at its right ascension, and in the plane whose normal
    /// there is `pole`.
    fn radial(&self, pole: [f64; 3]) -> [f64; 3] {
        let (s, c) = self.ra().sin_cos();
        normal([c, s, -(pole[0] * c + pole[1] * s) / pole[2]])
    }
}

/// A planned burn: Δv east, north and radial, m/s, and its duration, s.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Plan {
    pub dv: [f64; 3],
    pub seconds: f64,
}

/// What a burn did to the orbit against what its plan says it should.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct BurnCheck {
    /// The semi-major axis's change, m.
    pub da_m: f64,
    pub da_plan_m: f64,
    /// The inclination vector's change, degrees.
    pub di_deg: f64,
    pub di_plan_deg: f64,
}

/// The latest burn seen from its start.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Burn {
    /// The on-board clock at its start, s.
    pub start: f64,
    /// Its duration, s, once it has ended.
    pub seconds: Option<f64>,
    pub check: Option<BurnCheck>,
}

/// The event register's reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Event {
    pub code: [u8; 6],
    pub word: u16,
    pub clock: u32,
}

/// A star in a tracker's view.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Star {
    /// Its number, as sent: one in the tracker's own catalogue, it seems.
    pub number: u16,
    /// Its direction cosines along the tracker's x and y axes. In the
    /// recording of 2026-10-15 these, turned by the tracker's quaternion,
    /// land on real stars to 0.01° (β Centauri, α Pictoris and others).
    pub x: f32,
    pub y: f32,
}

/// A star tracker: where it looks (right ascension and declination,
/// degrees) and the stars it follows.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Tracker {
    pub ra_deg: f64,
    pub dec_deg: f64,
    /// None until their page has come.
    pub stars: Option<Vec<Star>>,
}

/// What the words say, from the latest pages.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Aocs {
    /// The on-board clock, seconds.
    pub clock: u32,
    pub orbit: Orbit,
    /// The orbit's inclination to the equator of the date, degrees.
    pub incl_deg: f64,
    /// The body's turn from its nominal attitude (x along the velocity, y
    /// south, z to the Earth), degrees about each of those axes.
    pub off_deg: Option<[f64; 3]>,
    /// The attitude error the satellite itself reports, arcseconds.
    pub error_arcsec: Option<[f64; 3]>,
    /// The turn about the pitch axis, degrees an hour.
    pub pitch_deg_h: Option<f64>,
    /// The Sun in J2000: right ascension and declination, degrees.
    pub sun_radec: Option<(f64, f64)>,
    /// The solar time at the satellite, hours.
    pub solar_hours: Option<f64>,
    /// The Sun's azimuth in the body frame, degrees: worked out from the
    /// Sun's direction and the body quaternion, and as sent.
    pub sun_azimuth_deg: Option<f64>,
    pub sun_azimuth_sent_deg: Option<f64>,
    pub trackers: [Option<Tracker>; 2],
    pub tracker_angle_deg: Option<f64>,
    pub plan: Option<Plan>,
    pub burning: bool,
    pub burn: Option<Burn>,
    /// The two telecommand counters, and how many times either changed.
    pub commands: [u16; 2],
    pub command_changes: u32,
    pub event: Option<Event>,
    pub event_changes: u32,
}

/// A burn while it is followed.
#[derive(Debug, Clone)]
struct BurnRun {
    burn: Burn,
    plan: Option<Plan>,
    before: Option<Orbit>,
    during: Vec<Orbit>,
}

/// The words gathered as frames come.
#[derive(Debug, Clone, Default)]
pub struct AocsRx {
    clock: Option<u32>,
    orbit: Option<Orbit>,
    plan: Option<Plan>,
    error: Option<[f64; 3]>,
    sun: Option<[f64; 3]>,
    /// The body quaternion, and the clock when it came.
    body: Option<([f64; 4], u32)>,
    heads: [Option<[f64; 4]>; 2],
    stars: [Option<Vec<Star>>; 2],
    pitch: Option<f64>,
    azimuth: Option<f64>,
    burn_state: Option<u16>,
    burn: Option<BurnRun>,
    commands: Option<[u16; 2]>,
    command_changes: u32,
    event: Option<Event>,
    event_changes: u32,
}

type Mat = [[f64; 3]; 3];

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn normal(v: [f64; 3]) -> [f64; 3] {
    let n = dot(v, v).sqrt();
    v.map(|a| a / n)
}

fn column(m: &Mat, c: usize) -> [f64; 3] {
    [m[0][c], m[1][c], m[2][c]]
}

fn apply(m: &Mat, v: [f64; 3]) -> [f64; 3] {
    m.map(|row| dot(row, v))
}

/// Precession: the matrix that takes a J2000 direction to the mean equator
/// and equinox of the date, `clock` seconds on the satellite's clock.
/// IAU 1976 angles (Lieske et al., A&A 58, 1977). Nutation, below 0.006°,
/// is left out.
fn precession(clock: u32) -> Mat {
    let t = (CLOCK_ZERO + f64::from(clock) - J2000) / CENTURY;
    let angle = |a: f64, b: f64| ((a + b * t) * t / 3600.0).to_radians().sin_cos();
    let (s1, c1) = angle(2306.2181, 0.30188); // ζ
    let (s2, c2) = angle(2306.2181, 1.09468); // z
    let (st, ct) = angle(2004.3109, -0.42665); // θ
    [
        [c1 * ct * c2 - s1 * s2, -s1 * ct * c2 - c1 * s2, -st * c2],
        [c1 * ct * s2 + s1 * c2, -s1 * ct * s2 + c1 * c2, -st * s2],
        [c1 * st, -s1 * st, ct],
    ]
}

/// The rotation matrix of unit quaternion w x y z: its columns are the
/// frame's axes in J2000.
fn matrix([w, x, y, z]: [f64; 4]) -> Mat {
    [
        [
            1.0 - 2.0 * (y * y + z * z),
            2.0 * (x * y - w * z),
            2.0 * (x * z + w * y),
        ],
        [
            2.0 * (x * y + w * z),
            1.0 - 2.0 * (x * x + z * z),
            2.0 * (y * z - w * x),
        ],
        [
            2.0 * (x * z - w * y),
            2.0 * (y * z + w * x),
            1.0 - 2.0 * (x * x + y * y),
        ],
    ]
}

/// The vector over its length, if that is 1 to within [`NORM_SLACK`].
/// (`N` is 3 for a direction and 4 for a quaternion.)
fn unit<const N: usize>(v: [f64; N]) -> Option<[f64; N]> {
    let n = v.iter().map(|a| a * a).sum::<f64>().sqrt();
    // A NaN fails the comparison too.
    ((n - 1.0).abs() < NORM_SLACK).then(|| v.map(|a| a / n))
}

fn radec(v: [f64; 3]) -> (f64, f64) {
    (
        v[1].atan2(v[0]).to_degrees().rem_euclid(360.0),
        v[2].clamp(-1.0, 1.0).asin().to_degrees(),
    )
}

fn be16(f: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([f[at], f[at + 1]])
}

fn be32(f: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([f[at], f[at + 1], f[at + 2], f[at + 3]])
}

/// `N` 1750A floats in a row.
fn floats<const N: usize>(f: &[u8], at: usize) -> [f64; N] {
    std::array::from_fn(|k| from_1750a(be32(f, at + 4 * k).to_be_bytes()))
}

/// A quaternion of four IEEE doubles, if it is a unit one.
fn quaternion(f: &[u8], at: usize) -> Option<[f64; 4]> {
    let mut q = [0.0; 4];
    for (k, v) in q.iter_mut().enumerate() {
        *v = WordType::Float64.read(f, at + 8 * k, false)?;
    }
    unit(q)
}

impl AocsRx {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the frames are known to be of this format: an orbit has come
    /// that is one.
    pub fn recognised(&self) -> bool {
        self.orbit.is_some()
    }

    /// A good transfer frame in, from its primary header to its CRC. Frames
    /// of another length or with no page number are passed over.
    pub fn push(&mut self, f: &[u8]) {
        // Version 1 TM frames (the two top bits 0, CCSDS 132.0-B §4.1.2).
        if f.len() != FRAME_BYTES || f[0] >> 6 != 0 || f[7] >= PAGES {
            return;
        }
        let page = f[7];
        let clock = be32(f, 12);
        self.clock = Some(clock);
        match page {
            0 => self.sun = unit(floats::<3>(f, 170)).or(self.sun),
            2 => self.page_2(f, clock),
            12 | 26 => {
                self.body = quaternion(f, 150).map(|q| (q, clock)).or(self.body);
                self.heads[0] = quaternion(f, 222).or(self.heads[0]);
                self.heads[1] = quaternion(f, 262).or(self.heads[1]);
            }
            13 | 27 => {
                self.stars = stars(f).map(Some);
                if page == 13 {
                    let [rate] = floats::<1>(f, 332);
                    self.pitch = (rate.abs() < 0.01).then_some(rate);
                }
            }
            15 => {
                let [az] = floats::<1>(f, 406);
                self.azimuth = (az.abs() < 7.0).then_some(az);
            }
            _ => {}
        }
        if page.is_multiple_of(4) {
            let e = floats::<3>(f, 80);
            if e.iter().all(|a| a.abs() < 0.5) {
                self.error = Some(e);
            }
        }
        if page.is_multiple_of(7) {
            let mut code = [0; 6];
            code.copy_from_slice(&f[124..130]);
            let e = Event {
                code,
                word: be16(f, 130),
                clock: be32(f, 132),
            };
            if self.event.is_some_and(|was| was != e) {
                self.event_changes += 1;
            }
            self.event = Some(e);
        }
        let c = [be16(f, 18), be16(f, 20)];
        if self.commands.is_some_and(|was| was != c) {
            self.command_changes += 1;
        }
        self.commands = Some(c);
        // After page 2: a burn that starts in this frame has this orbit
        // before it.
        for (at, half) in [(470, 0.0), (486, 0.5)] {
            self.burn_state(be16(f, at), f64::from(clock) + half);
        }
    }

    /// The orbit and the plan.
    fn page_2(&mut self, f: &[u8], clock: u32) {
        let [a, ex, ey, ix, iy, lon, earth] = floats::<7>(f, 146);
        let o = Orbit {
            clock,
            a_km: a / 1000.0,
            ecc: [ex, ey],
            incl: [ix, iy],
            lon_rad: lon,
            earth_rad: earth,
        };
        // A geosynchronous orbit, near enough; other telemetry with this
        // length does not pass.
        let orbit = (35_000.0..50_000.0).contains(&o.a_km)
            && ex.hypot(ey) < 0.5
            && ix.hypot(iy) < 0.5
            && lon.abs() < 7.0
            && earth.abs() < 7.0;
        if !orbit {
            return;
        }
        let [east, north, radial] = floats::<3>(f, 210);
        let [seconds] = floats::<1>(f, 226);
        let dv = [east, north, radial];
        if dv.iter().all(|v| v.abs() < 100.0) && (0.0..86_400.0).contains(&seconds) {
            self.plan = Some(Plan { dv, seconds });
        }
        self.orbit = Some(o);
        if let Some(run) = &mut self.burn {
            match run.burn.seconds {
                None => run.during.push(o),
                Some(_) if run.burn.check.is_none() => run.burn.check = run.check(o),
                Some(_) => {}
            }
        }
    }

    fn burn_state(&mut self, state: u16, at: f64) {
        let was = self.burn_state.replace(state);
        match (was == Some(BURNING), state == BURNING) {
            // A burn already on when the decoder started has no known start.
            (false, true) if was.is_some() => {
                self.burn = Some(BurnRun {
                    burn: Burn {
                        start: at,
                        seconds: None,
                        check: None,
                    },
                    plan: self.plan,
                    before: self.orbit,
                    during: Vec::new(),
                });
            }
            (true, false) => {
                if let Some(run) = &mut self.burn {
                    run.burn.seconds = Some(at - run.burn.start);
                }
            }
            _ => {}
        }
    }

    /// The reading, once an orbit has come (which is also what tells this
    /// format from another of the same length).
    pub fn view(&self) -> Option<Aocs> {
        let orbit = self.orbit?;
        let clock = self.clock?;
        // The orbit's angles brought on (or back) from page 2 to a clock.
        let at = |clock: u32| Orbit {
            earth_rad: orbit.earth_rad
                + EARTH_RATE * f64::from(clock.wrapping_sub(orbit.clock) as i32),
            ..orbit
        };
        let now = at(clock);
        // Everything is compared in the frame of the date.
        let date = precession(orbit.clock);
        let pole = apply(&date, orbit.pole());
        let body = self.body.map(|(q, _)| matrix(q));
        let off_deg = self.body.map(|(q, when)| {
            // The nominal attitude when the quaternion came: the satellite
            // turns with the Earth, 0.06° in half a cycle of pages.
            let b = matrix(q);
            let r = at(when).radial(pole);
            let z = r.map(|a| -a);
            // East along the orbit: the orbit normal cross the radius.
            let x = normal(cross(pole, r));
            let nom = [x, cross(z, x), z];
            // nominalᵀ · body: for a small turn its antisymmetric part is
            // the rotation vector.
            let el = |i: usize, j: usize| dot(nom[i], apply(&date, column(&b, j)));
            [
                0.5 * (el(2, 1) - el(1, 2)),
                0.5 * (el(0, 2) - el(2, 0)),
                0.5 * (el(1, 0) - el(0, 1)),
            ]
            .map(|a: f64| a.clamp(-1.0, 1.0).asin().to_degrees())
        });
        let sun_radec = self.sun.map(radec);
        let solar_hours = self.sun.map(|s| {
            let (ra, _) = radec(apply(&date, s));
            (12.0 + (now.ra().to_degrees() - ra) / 15.0).rem_euclid(24.0)
        });
        let bore = self.heads.map(|q| q.map(|q| column(&matrix(q), 2)));
        let tracker = |k: usize| {
            bore[k].map(|v| {
                let (ra_deg, dec_deg) = radec(v);
                Tracker {
                    ra_deg,
                    dec_deg,
                    stars: self.stars[k].clone(),
                }
            })
        };
        Some(Aocs {
            clock,
            orbit,
            incl_deg: pole[0].hypot(pole[1]).atan2(pole[2]).to_degrees(),
            off_deg,
            error_arcsec: self.error.map(|e| e.map(|a| a.to_degrees() * 3600.0)),
            pitch_deg_h: self.pitch.map(|r| r.to_degrees() * 3600.0),
            sun_radec,
            solar_hours,
            sun_azimuth_deg: self.sun.zip(body).map(|(s, b)| {
                let (x, z) = (dot(column(&b, 0), s), dot(column(&b, 2), s));
                x.atan2(z).to_degrees().rem_euclid(360.0)
            }),
            sun_azimuth_sent_deg: self.azimuth.map(|a| a.to_degrees().rem_euclid(360.0)),
            trackers: [tracker(0), tracker(1)],
            tracker_angle_deg: bore[0]
                .zip(bore[1])
                .map(|(a, b)| dot(a, b).clamp(-1.0, 1.0).acos().to_degrees()),
            plan: self.plan,
            burning: self.burn_state == Some(BURNING),
            burn: self.burn.as_ref().map(|r| r.burn),
            commands: self.commands.unwrap_or_default(),
            command_changes: self.command_changes,
            event: self.event,
            event_changes: self.event_changes,
        })
    }
}

impl BurnRun {
    /// The orbit's change across the burn against Gauss's planetary
    /// equations for a near-circular orbit: Δa = 2a/v · Δv east, and the
    /// inclination vector's change Δv north/v towards the satellite's right
    /// ascension at mid-burn, shortened by the arc the burn covers. As
    /// `compute_burn_windows` in the script.
    fn check(&self, after: Orbit) -> Option<BurnCheck> {
        let (plan, before) = (self.plan?, self.before?);
        let mid = self.during.get(self.during.len() / 2)?;
        let a = before.a_km;
        let v = (MU / a).sqrt() * 1000.0;
        let seconds = if plan.seconds > 0.0 {
            plan.seconds
        } else {
            self.burn.seconds?
        };
        let half = EARTH_RATE * seconds / 2.0;
        let arc = if half > 1e-6 { half.sin() / half } else { 1.0 };
        let di = [0, 1].map(|k| after.incl[k] - before.incl[k]);
        // The planned change's size alone: its direction is the right
        // ascension, which the angle below compares.
        let (s, c) = mid.ra().sin_cos();
        let planned = plan.dv[1] / v * arc;
        let di_plan = [planned * c, planned * s];
        Some(BurnCheck {
            da_m: (after.a_km - before.a_km) * 1000.0,
            da_plan_m: 2.0 * a * 1000.0 / v * plan.dv[0],
            di_deg: di[0].hypot(di[1]).to_degrees(),
            di_plan_deg: di_plan[0].hypot(di_plan[1]).to_degrees(),
        })
    }
}

/// The stars each tracker follows, from the 15 records: a record's top two bits name the head
/// (01: A, 10: B), and its two floats are the star's place in the head's
/// view, as direction cosines.
fn stars(f: &[u8]) -> [Vec<Star>; 2] {
    let mut out = [Vec::new(), Vec::new()];
    for at in STAR_RECORDS {
        let head = match f[at] >> 6 {
            1 => 0,
            2 => 1,
            _ => continue,
        };
        let [x, y] = [at + 4, at + 8].map(|at| f32::from_bits(be32(f, at)));
        // A NaN fails the comparison too.
        if x.hypot(y) <= 1.0 {
            out[head].push(Star {
                number: be16(f, at + 2),
                x,
                y,
            });
        }
    }
    out
}

impl Aocs {
    /// The reading as rows for a card or a console: a label and its text.
    pub fn lines(&self) -> Vec<(&'static str, String)> {
        let o = &self.orbit;
        let mut out = vec![
            (
                "Position",
                format!(
                    "{:.4}°E · orbit inclined {:.4}°",
                    o.lon_rad.to_degrees().rem_euclid(360.0),
                    self.incl_deg,
                ),
            ),
            (
                "Orbit",
                format!(
                    "semi-major axis {:.3} km · eccentricity {:.2e}",
                    o.a_km,
                    o.ecc[0].hypot(o.ecc[1])
                ),
            ),
        ];
        if let Some(d) = self.off_deg {
            out.push((
                "Attitude",
                format!(
                    "{:+.3}° about the velocity, {:+.3}° about south, {:+.3}° about the \
                     Earth line",
                    d[0], d[1], d[2]
                ),
            ));
        }
        if let Some(e) = self.error_arcsec {
            out.push((
                "Attitude error",
                format!("x {:+.1}″ · y {:+.1}″ · z {:+.1}″", e[0], e[1], e[2]),
            ));
        }
        if let Some(r) = self.pitch_deg_h {
            out.push(("Pitch rate", format!("{r:+.3}° an hour")));
        }
        if let (Some((ra, dec)), Some(h)) = (self.sun_radec, self.solar_hours) {
            // Whole minutes first, so 59.6 minutes carries into the hour.
            let m = (h * 60.0).round() as u32 % 1440;
            out.push((
                "Sun (J2000)",
                format!(
                    "RA {ra:.2}° dec {dec:+.2}° · solar time at the satellite {:02}:{:02}",
                    m / 60,
                    m % 60
                ),
            ));
        }
        let azimuth = match (self.sun_azimuth_deg, self.sun_azimuth_sent_deg) {
            (Some(a), Some(b)) => Some(format!("{a:.2}° (sent: {b:.2}°)")),
            (Some(a), None) => Some(format!("{a:.2}°")),
            (None, Some(b)) => Some(format!("{b:.2}° (sent)")),
            (None, None) => None,
        };
        if let Some(s) = azimuth {
            out.push(("Sun azimuth", s));
        }
        for (t, label) in self
            .trackers
            .iter()
            .zip(["Star tracker A", "Star tracker B"])
        {
            if let Some(t) = t {
                let mut s = format!("RA {:.2}° dec {:+.2}°", t.ra_deg, t.dec_deg);
                if let Some(n) = t.stars.as_ref().map(Vec::len) {
                    s += &format!(" · {n} star{}", if n == 1 { "" } else { "s" });
                }
                out.push((label, s));
            }
        }
        if let Some(a) = self.tracker_angle_deg {
            out.push(("Between trackers", format!("{a:.3}°")));
        }
        if let Some(p) = self.plan {
            out.push((
                "Planned burn",
                format!(
                    "Δv east {:+.4}, north {:+.4}, radial {:+.4} m/s · {:.1} s",
                    p.dv[0], p.dv[1], p.dv[2], p.seconds
                ),
            ));
        }
        let mut burn = if self.burning { "active" } else { "none" }.to_string();
        if let Some(b) = self.burn {
            let ago = f64::from(self.clock) - b.start;
            match b.seconds {
                None => burn += &format!(" for {ago:.0} s"),
                Some(s) => burn += &format!(" · last {s:.1} s long, started {ago:.0} s ago"),
            }
            if let Some(c) = b.check {
                burn += &format!(
                    " · semi-major axis {:+.1} m (plan {:+.1} m), inclination vector {:.5}° \
                     (plan {:.5}°)",
                    c.da_m, c.da_plan_m, c.di_deg, c.di_plan_deg
                );
            }
        }
        out.push(("Burn", burn));
        out.push((
            "Commands",
            format!(
                "counters {} and {} · changed {} time(s)",
                self.commands[0], self.commands[1], self.command_changes
            ),
        ));
        if let Some(e) = self.event {
            let code: String = e.code.iter().map(|b| format!("{b:02X}")).collect();
            out.push((
                "Event register",
                format!(
                    "{code}h · {} · clock {} · changed {} time(s)",
                    e.word, e.clock, self.event_changes
                ),
            ));
        }
        out
    }
}

/// A frame's data (what follows the primary header, less the CRC) as this
/// format has it, for test signals: made-up but consistent words for a
/// satellite at 172°E, the page `n % 28`, the clock counting with `n`.
pub fn example_data(n: u32) -> Vec<u8> {
    let mut f = vec![0u8; FRAME_BYTES];
    let page = (n % u32::from(PAGES)) as u8;
    let clock = 300_000_000 + n;
    fn put(f: &mut [u8], at: usize, b: &[u8]) {
        f[at..at + b.len()].copy_from_slice(b);
    }
    let floats = |f: &mut [u8], at: usize, v: &[f64]| {
        for (k, &v) in v.iter().enumerate() {
            put(f, at + 4 * k, &to_1750a(v));
        }
    };
    f[7] = page;
    put(&mut f, 12, &clock.to_be_bytes());
    put(&mut f, 18, &41u16.to_be_bytes());
    put(&mut f, 20, &40u16.to_be_bytes());
    let lon = 172f64.to_radians();
    let earth = 1.0 + EARTH_RATE * f64::from(n);
    // Directions are made in the frame of the date and sent in J2000: the
    // precession's inverse is its transpose.
    let date = precession(clock);
    let to_j2000: Mat = std::array::from_fn(|k| column(&date, k));
    if page.is_multiple_of(4) {
        floats(&mut f, 80, &[1e-5, -2e-5, 3e-5]);
    }
    if page.is_multiple_of(7) {
        put(&mut f, 124, &[0x18, 0x01, 0xC0, 0x02, 0x00, 0x08]);
        put(&mut f, 130, &7u16.to_be_bytes());
        put(&mut f, 132, &299_999_000u32.to_be_bytes());
    }
    match page {
        // The Sun at the equinox of the date.
        0 => floats(&mut f, 170, &apply(&to_j2000, [1.0, 0.0, 0.0])),
        2 => {
            // An orbit inclined by 5e-4 rad to the equator of the date.
            let [px, py, pz] = apply(&to_j2000, normal([4e-4, -3e-4, 1.0]));
            floats(
                &mut f,
                146,
                &[42_165_000.0, 1e-4, 2e-4, -py / pz, px / pz, lon, earth],
            );
            floats(&mut f, 210, &[0.01, -0.5, 0.0, 0.0, 600.0]);
        }
        12 | 26 => {
            // z to the Earth, y south, x east, for right ascension `ra`:
            // from the axes' matrix, whose trace gives no small divisor
            // here, w = (R21 − R12)/4x and so on (Shepperd's method).
            let ra = lon + earth;
            let (s, c) = ra.sin_cos();
            let m = [[-s, 0.0, -c], [c, 0.0, -s], [0.0, -1.0, 0.0]];
            let axes: Mat = std::array::from_fn(|k| apply(&to_j2000, column(&m, k)));
            let q = from_matrix(&std::array::from_fn(|k| column(&axes, k)));
            for at in [150, 222] {
                for (k, v) in q.iter().enumerate() {
                    put(&mut f, at + 8 * k, &v.to_be_bytes());
                }
            }
            // Tracker B turned 90° about the body's x axis.
            let r = std::f64::consts::FRAC_1_SQRT_2;
            let [w, x, y, z] = q;
            let b = [r * (w - x), r * (w + x), r * (y + z), r * (z - y)];
            for (k, v) in b.iter().enumerate() {
                put(&mut f, 262 + 8 * k, &v.to_be_bytes());
            }
        }
        13 | 27 => {
            for (k, at) in STAR_RECORDS.into_iter().take(5).enumerate() {
                f[at] = if k < 3 { 0x41 } else { 0x82 };
                put(&mut f, at + 2, &(100 + k as u16).to_be_bytes());
                put(&mut f, at + 4, &(0.05 * k as f32 - 0.1).to_be_bytes());
                put(&mut f, at + 8, &(-0.1f32).to_be_bytes());
            }
            floats(&mut f, 332, &[-EARTH_RATE]);
        }
        15 => floats(&mut f, 406, &[1.25]),
        _ => {}
    }
    f[6..FRAME_BYTES - 2].to_vec()
}

/// The quaternion w x y z of a rotation matrix (Shepperd's method: divide
/// by the largest component).
fn from_matrix(m: &Mat) -> [f64; 4] {
    let t = m[0][0] + m[1][1] + m[2][2];
    let sq = [t, m[0][0], m[1][1], m[2][2]];
    let k = (0..4).max_by(|&a, &b| sq[a].total_cmp(&sq[b])).unwrap_or(0);
    let mut q = [0.0; 4];
    if k == 0 {
        q[0] = 0.5 * (1.0 + t).sqrt();
        let d = 4.0 * q[0];
        q[1] = (m[2][1] - m[1][2]) / d;
        q[2] = (m[0][2] - m[2][0]) / d;
        q[3] = (m[1][0] - m[0][1]) / d;
    } else {
        let (i, j, l) = (k - 1, k % 3, (k + 1) % 3);
        q[k] = 0.5 * (1.0 + 2.0 * m[i][i] - t).sqrt();
        let d = 4.0 * q[k];
        q[0] = (m[l][j] - m[j][l]) / d;
        q[j + 1] = (m[j][i] + m[i][j]) / d;
        q[l + 1] = (m[l][i] + m[i][l]) / d;
    }
    q
}

#[cfg(test)]
mod tests {
    use super::*;
    use decsat_modem::ccsds;

    fn frame(n: u32) -> Vec<u8> {
        ccsds::tm_frame(FRAME_BYTES, 0x2DF, 0, n as u8, n as u8, &example_data(n))
    }

    #[test]
    fn reads_the_orbit_the_attitude_and_the_trackers() {
        let mut rx = AocsRx::new();
        rx.push(&frame(0));
        rx.push(&frame(1));
        assert!(rx.view().is_none(), "not before the orbit");
        for n in 2..28 {
            rx.push(&frame(n));
        }
        let v = rx.view().expect("view");
        assert!((v.orbit.lon_rad.to_degrees() - 172.0).abs() < 1e-4);
        assert!((v.orbit.a_km - 42_165.0).abs() < 0.01);
        // The body is made on its nominal attitude for an equatorial orbit;
        // this one's plane is 0.029° off, which shows about the other axes.
        let off = v.off_deg.expect("attitude");
        assert!(off[1].abs() < 1e-4, "{off:?}");
        assert!((off[0].hypot(off[2]) - 0.0286).abs() < 1e-3, "{off:?}");
        assert!((v.incl_deg - 0.028_65).abs() < 1e-4, "{}", v.incl_deg);
        // The same some pages later: read against its own time.
        for n in 28..39 {
            rx.push(&frame(n));
        }
        let later = rx.view().expect("view").off_deg.expect("attitude");
        assert!(later[1].abs() < 1e-4, "{later:?}");
        let e = v.error_arcsec.expect("error");
        assert!((e[0] - 2.063).abs() < 0.01 && (e[1] + 4.125).abs() < 0.01);
        assert!((v.pitch_deg_h.expect("rate") + 15.041).abs() < 0.001);
        // The Sun at right ascension 0: the hour angle is the satellite's
        // right ascension, 1 rad + 172°.
        let h = v.solar_hours.expect("solar time");
        assert!((h - 3.288).abs() < 0.01, "{h}");
        // The Sun's azimuth from the Earth line towards the east: with the
        // Sun at the equinox of the date, atan2(−sin ra, −cos ra).
        let ra = 229.296 + 26.0 * EARTH_RATE.to_degrees();
        let az = v.sun_azimuth_deg.expect("azimuth");
        let want = (180.0 + ra).rem_euclid(360.0);
        let err = (az - want + 180.0).rem_euclid(360.0) - 180.0;
        assert!(err.abs() < 0.01, "{az} {want}");
        let [a, b] = v.trackers.clone().map(|t| t.expect("tracker"));
        let (a, b) = (a.stars.expect("stars"), b.stars.expect("stars"));
        assert_eq!((a.len(), b.len()), (3, 2));
        let star = |number, x| Star { number, x, y: -0.1 };
        assert_eq!((a[0], b[1]), (star(100, -0.1), star(104, 0.1)));
        assert!((v.tracker_angle_deg.expect("angle") - 90.0).abs() < 1e-6);
        assert_eq!(v.commands, [41, 40]);
        assert_eq!(v.event.expect("event").clock, 299_999_000);
        assert!(!v.burning && v.burn.is_none());
        assert!(v.lines()[0].1.starts_with("172.0000°E"), "{:?}", v.lines());
    }

    /// The words of a recording of the satellite, 2026-10-15 08:54 UTC:
    /// made by no code of ours, so it tells whether the reference frames
    /// are right, which [`example_data`] cannot.
    #[test]
    fn a_real_recording_agrees_with_astronomy() {
        let clock = 295_767_000;
        let sun = [-0.929_437_76, -0.338_542_82, -0.146_746_22];
        let rx = AocsRx {
            clock: Some(clock),
            orbit: Some(Orbit {
                clock,
                a_km: 42_166.08,
                ecc: [-1.07e-8, 1.713e-5],
                incl: [-0.000_531_940_95, 0.002_710_547_76],
                lon_rad: 3.001_881_12,
                earth_rad: 2.750_544_55,
            }),
            sun: unit(sun),
            body: unit([
                0.615_226_592_723_951_5,
                -0.614_436_808_907_340_6,
                -0.348_496_607_901_934_2,
                0.350_019_659_084_867_4,
            ])
            .map(|q| (q, clock + 10)),
            ..AocsRx::default()
        };
        let v = rx.view().expect("view");
        // The Sun by the Astronomical Almanac's short formula, which is
        // good to 0.01° and gives the frame of the date.
        let d = (CLOCK_ZERO + f64::from(clock) - J2000) / 86_400.0;
        let g = (357.528 + 0.985_600_3 * d).to_radians();
        let l =
            (280.460 + 0.985_647_4 * d + 1.915 * g.sin() + 0.020 * (2.0 * g).sin()).to_radians();
        let e = (23.439 - 4e-7 * d).to_radians();
        let want = [l.cos(), e.cos() * l.sin(), e.sin() * l.sin()];
        let off = |a, b| dot(a, b).clamp(-1.0, 1.0).acos().to_degrees();
        let sun = normal(sun);
        assert!(off(apply(&precession(clock), sun), want) < 0.02);
        assert!(off(sun, want) > 0.3, "J2000, not the date's frame");
        // The Earth's angle is the sidereal time of the date.
        let gmst = (280.460_618_37 + 360.985_647_366_29 * d).rem_euclid(360.0);
        assert!(
            (v.orbit.earth_rad.to_degrees() - gmst).abs() < 0.15,
            "{gmst}"
        );
        // A satellite kept on station, on its nominal attitude.
        assert!((v.incl_deg - 0.031).abs() < 0.001, "{}", v.incl_deg);
        let a = v.off_deg.expect("attitude");
        assert!(a.iter().all(|a| a.abs() < 0.1), "{a:?}");
        // 20:37: UTC, 172° of longitude and the equation of time (14 min).
        let h = v.solar_hours.expect("solar time");
        let utc = (d + 0.5).fract() * 24.0;
        let want = (utc + 171.995 / 15.0 + 14.1 / 60.0).rem_euclid(24.0);
        assert!((h - want).abs() < 0.02, "{h} {want}");
    }

    #[test]
    fn times_a_burn_and_checks_it_against_the_plan() {
        let mut rx = AocsRx::new();
        // Burning from n = 100 to 699.5: the state's half-second word goes
        // back first. The semi-major axis rises by what 0.01 m/s gives.
        for n in 0..760 {
            let mut f = frame(n);
            if (100..700).contains(&n) {
                f[470..472].copy_from_slice(&BURNING.to_be_bytes());
                if n != 699 {
                    f[486..488].copy_from_slice(&BURNING.to_be_bytes());
                }
            }
            if n >= 700 && f[7] == 2 {
                f[146..150].copy_from_slice(&to_1750a(42_165_274.0));
            }
            rx.push(&f);
            if n == 400 {
                assert!(rx.view().expect("view").burning);
            }
        }
        let b = rx.view().expect("view").burn.expect("burn");
        assert_eq!((b.start, b.seconds), (300_000_100.0, Some(599.5)));
        let c = b.check.expect("check");
        // 2a/v · Δv = 2 · 42 165 km / 3074.6 m/s · 0.01 m/s.
        assert!((c.da_plan_m - 274.3).abs() < 0.2, "{c:?}");
        assert!((c.da_m - 274.0).abs() < 4.0, "{c:?}");
        // 0.5 m/s of 3074.6 is 0.00932°.
        assert!((c.di_plan_deg - 0.009_32).abs() < 1e-5, "{c:?}");
        // The orbit's plane stays, but for the 1750A floats' last bit.
        assert!(c.di_deg < 1e-6, "{c:?}");
    }

    #[test]
    fn other_telemetry_gives_nothing() {
        let mut rx = AocsRx::new();
        for n in 0..56u8 {
            // The same length and page numbers, other contents.
            let mut f = vec![0x55; FRAME_BYTES];
            f[0] = 0x2D;
            f[7] = n % PAGES;
            rx.push(&f);
            rx.push(&f[..256]);
            rx.push(&[]);
        }
        assert!(!rx.recognised() && rx.view().is_none());
    }
}
