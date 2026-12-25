// SPDX-License-Identifier: GPL-3.0-or-later
//! Temporary Flight Restrictions: reads the FAA's detail files (tfr.faa.gov, XNOTAM-Update XML)
//! into outlines, altitudes and schedules. No network here; `dispatch-gui` fetches the files.
//!
//! Ported from TFR-TAK (S2 Underground, used with permission), with its rules: what can't be read
//! for certain becomes a warning and the cautious choice (shown as active, the FAA's own outline,
//! or no outline and "read the NOTAM"), and never disappears silently. The NOTAM text is the
//! authority. For awareness only, not for flight planning.

use crate::cot::{elements, Element};
use crate::geo::LatLon;

pub const FOREVER: i64 = i64::MAX;
const MIN: i64 = 60_000;
const DAY: i64 = 1440 * MIN;
const NM: f64 = 1852.0;
/// Largest detail file read; the largest seen is 200 kB.
pub const MAX_FILE: usize = 4 * 1024 * 1024;
/// Longest straight piece of a drawn edge, metres.
const MAX_EDGE: f64 = 5000.0;

/// "6/4199" as its year digit and number.
pub fn notam_id(s: &str) -> Option<(u32, u32)> {
    let (y, n) = s.trim().split_once('/')?;
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if y.len() != 1 || !(1..=5).contains(&n.len()) || !digits(y) || !digits(n) {
        return None;
    }
    Some((y.parse().ok()?, n.parse().ok()?))
}

// ------------------------------------------------------------------------------------------------
// Categories and altitudes

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    Security,
    Vip,
    Hazard,
    Emergency,
    Space,
    Sports,
    Uas,
    Pressure,
    Special,
    Other,
}

impl Category {
    /// From the regulation cited, else the type word in the FAA's list.
    pub fn of(cfr: &str, list_type: &str) -> Category {
        use Category::*;
        let by_rule = [
            ("99.7", Security),
            ("91.141", Vip),
            ("91.137", Hazard),
            ("91.138", Hazard),
            ("91.139", Emergency),
            ("91.143", Space),
            ("91.145", Sports),
            ("91.144", Pressure),
            ("44812", Uas),
        ];
        let by_word = [
            ("SECURITY", Security),
            ("VIP", Vip),
            ("HAZARD", Hazard),
            ("SPACE", Space),
            ("SPORT", Sports),
            ("AIR SHOW", Sports),
            ("UAS", Uas),
            ("PRESSURE", Pressure),
            ("SPECIAL", Special),
        ];
        let (c, t) = (cfr.trim().to_uppercase(), list_type.to_uppercase());
        let rule = by_rule.iter().find(|r| c.starts_with(r.0));
        rule.or_else(|| by_word.iter().find(|w| t.contains(w.0)))
            .map_or(if c == "SPECIAL" { Special } else { Other }, |x| x.1)
    }

    pub fn label(self) -> &'static str {
        match self {
            Category::Security => "Security",
            Category::Vip => "VIP",
            Category::Hazard => "Hazard / disaster",
            Category::Emergency => "Emergency air traffic",
            Category::Space => "Space operations",
            Category::Sports => "Air show / sports",
            Category::Uas => "Drones, public gathering",
            Category::Pressure => "High barometric pressure",
            Category::Special => "Special",
            Category::Other => "Other",
        }
    }

    pub fn rgb(self) -> [u8; 3] {
        match self {
            Category::Security => [229, 57, 53],
            Category::Vip => [255, 40, 40],
            Category::Hazard | Category::Emergency => [255, 143, 0],
            Category::Space => [30, 136, 229],
            Category::Sports => [253, 216, 53],
            Category::Uas => [171, 71, 188],
            _ => [150, 150, 150],
        }
    }
}

/// A floor or ceiling as published; never converted from one reference to another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Altitude {
    Agl(u32),
    Msl(u32),
    /// Flight level, hundreds of feet.
    Fl(u32),
    Unknown,
}

impl Altitude {
    fn read(code: &str, value: &str, unit: &str) -> Altitude {
        let v = match value.trim().parse::<f64>() {
            Ok(v) if (0.0..=100_000.0).contains(&v.round()) => v.round() as u32,
            _ => return Altitude::Unknown,
        };
        let up = |s: &str| s.trim().to_uppercase();
        match (up(unit).as_str(), up(code).as_str()) {
            ("FL", _) => Altitude::Fl(v),
            ("FT", "HEI") => Altitude::Agl(v),
            ("FT", "ALT") => Altitude::Msl(v),
            _ => Altitude::Unknown,
        }
    }
}

impl std::fmt::Display for Altitude {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let feet = |v: u32| match v {
            1000.. => format!("{},{:03}", v / 1000, v % 1000),
            _ => v.to_string(),
        };
        match *self {
            Altitude::Agl(0) | Altitude::Msl(0) => write!(f, "SFC"),
            Altitude::Agl(v) => write!(f, "{} ft AGL", feet(v)),
            Altitude::Msl(v) => write!(f, "{} ft MSL", feet(v)),
            Altitude::Fl(v) => write!(f, "FL{v:03}"),
            Altitude::Unknown => write!(f, "unknown"),
        }
    }
}

// ------------------------------------------------------------------------------------------------
// Schedules. Every time in the files is UTC, whatever the time zone field says.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Active,
    /// Published, not started yet.
    Pending,
    /// Between daily windows or periods.
    Between,
    Ended,
}

/// A window each day, in minutes after 0000Z.
#[derive(Clone, Copy, Debug)]
struct Daily {
    from: i64,
    to: i64,
    /// Days it may start on, bit 0 for Monday; 0 for every day.
    days: u8,
    /// The NOTAM's local zone, minutes from UTC.
    zone: i64,
}

#[derive(Clone, Copy, Debug)]
struct Period {
    start: i64,
    end: i64,
    daily: Option<Daily>,
}

impl Period {
    /// The daily windows (or the whole period) that end after t, earliest first.
    fn stretches(&self, t: i64) -> impl Iterator<Item = (i64, i64)> + '_ {
        let from = t.max(self.start);
        let day0 = from.div_euclid(DAY);
        let n = if self.daily.is_some() { 10 } else { 1 };
        (0..n)
            .filter_map(move |i| {
                let Some(d) = self.daily else {
                    return Some((self.start, self.end));
                };
                let open = (day0 - 1 + i) * DAY + d.from * MIN;
                // whether UTC or local days are meant isn't documented: either counts, which
                // can only show a restriction on more days than published
                let on = |t: i64| d.days >> (t.div_euclid(DAY) + 3).rem_euclid(7) & 1 == 1;
                if d.days != 0 && !on(open) && !on(open + d.zone * MIN) {
                    return None;
                }
                let long = (d.to - d.from - 1).rem_euclid(1440) + 1;
                Some((open.max(self.start), (open + long * MIN).min(self.end)))
            })
            .filter(move |(a, b)| a < b && *b > t)
    }
}

/// When an area is in effect.
#[derive(Clone, Debug)]
pub struct Schedule {
    periods: Vec<Period>,
    /// Part of it couldn't be read: taken as active from its first start to its last end.
    pub uncertain: bool,
}

impl Schedule {
    fn first(&self) -> i64 {
        self.periods.iter().map(|p| p.start).min().unwrap_or(0)
    }
    fn last(&self) -> i64 {
        self.periods.iter().map(|p| p.end).max().unwrap_or(FOREVER)
    }
    fn stretches(&self, t: i64) -> Vec<(i64, i64)> {
        if self.uncertain {
            return Some((self.first(), self.last()))
                .filter(|s| s.1 > t)
                .into_iter()
                .collect();
        }
        self.periods.iter().flat_map(|p| p.stretches(t)).collect()
    }
    pub fn state(&self, t: i64) -> State {
        let s = self.stretches(t);
        if s.iter().any(|s| s.0 <= t) {
            State::Active
        } else if s.is_empty() {
            State::Ended
        } else if t < self.first() {
            State::Pending
        } else {
            State::Between
        }
    }
}

// ------------------------------------------------------------------------------------------------
// WGS84 geodesics (Vincenty): degrees and metres

const A: f64 = 6_378_137.0;
const F: f64 = 1.0 / 298.257_223_563;
const B: f64 = A * (1.0 - F);

fn series(cos2_alpha: f64) -> (f64, f64) {
    let u2 = cos2_alpha * (A * A - B * B) / (B * B);
    (
        1.0 + u2 / 16384.0 * (4096.0 + u2 * (-768.0 + u2 * (320.0 - 175.0 * u2))),
        u2 / 1024.0 * (256.0 + u2 * (-128.0 + u2 * (74.0 - 47.0 * u2))),
    )
}

fn d_sigma(b: f64, sin: f64, cos: f64, c2m: f64) -> f64 {
    let q = 2.0 * c2m * c2m - 1.0;
    b * sin
        * (c2m
            + b / 4.0
                * (cos * q - b / 6.0 * c2m * (4.0 * sin * sin - 3.0) * (4.0 * c2m * c2m - 3.0)))
}

fn longitude_term(cos2_alpha: f64, sigma: f64, sin: f64, cos: f64, c2m: f64) -> f64 {
    let c = F / 16.0 * cos2_alpha * (4.0 + F * (4.0 - 3.0 * cos2_alpha));
    (1.0 - c) * F * (sigma + c * sin * (c2m + c * cos * (2.0 * c2m * c2m - 1.0)))
}

fn destination(from: LatLon, azimuth: f64, m: f64) -> LatLon {
    let (sin_a1, cos_a1) = azimuth.to_radians().sin_cos();
    let tan_u1 = (1.0 - F) * from.lat.to_radians().tan();
    let cos_u1 = 1.0 / (1.0 + tan_u1 * tan_u1).sqrt();
    let sin_u1 = tan_u1 * cos_u1;
    let sigma1 = tan_u1.atan2(cos_a1);
    let sin_alpha = cos_u1 * sin_a1;
    let cos2_alpha = 1.0 - sin_alpha * sin_alpha;
    let (a, b) = series(cos2_alpha);
    let mut sigma = m / (B * a);
    for _ in 0..200 {
        let was = sigma;
        let (s, c) = sigma.sin_cos();
        sigma = m / (B * a) + d_sigma(b, s, c, (2.0 * sigma1 + sigma).cos());
        if (sigma - was).abs() < 1e-12 {
            break;
        }
    }
    let (s, c) = sigma.sin_cos();
    let c2m = (2.0 * sigma1 + sigma).cos();
    let x = sin_u1 * s - cos_u1 * c * cos_a1;
    let lat = (sin_u1 * c + cos_u1 * s * cos_a1).atan2((1.0 - F) * sin_alpha.hypot(x));
    let lambda = (s * sin_a1).atan2(cos_u1 * c - sin_u1 * s * cos_a1);
    let l = lambda - sin_alpha * longitude_term(cos2_alpha, sigma, s, c, c2m);
    LatLon {
        lat: lat.to_degrees(),
        lon: (from.lon + l.to_degrees() + 180.0).rem_euclid(360.0) - 180.0,
    }
}

/// (distance, azimuth at a). Falls back to a sphere for nearly opposite points.
fn inverse(a: LatLon, b: LatLon) -> (f64, f64) {
    let l = (b.lon - a.lon).to_radians();
    let u = |p: LatLon| ((1.0 - F) * p.lat.to_radians().tan()).atan().sin_cos();
    let ((su1, cu1), (su2, cu2)) = (u(a), u(b));
    let mut lambda = l;
    for _ in 0..200 {
        let (sl, cl) = lambda.sin_cos();
        let (x, y) = (cu2 * sl, cu1 * su2 - su1 * cu2 * cl);
        let s = x.hypot(y);
        if s == 0.0 {
            return (0.0, 0.0);
        }
        let c = su1 * su2 + cu1 * cu2 * cl;
        let sigma = s.atan2(c);
        let sin_alpha = cu1 * cu2 * sl / s;
        let cos2_alpha = 1.0 - sin_alpha * sin_alpha;
        let c2m = match cos2_alpha {
            0.0 => 0.0,
            k => c - 2.0 * su1 * su2 / k,
        };
        let was = lambda;
        lambda = l + sin_alpha * longitude_term(cos2_alpha, sigma, s, c, c2m);
        if (lambda - was).abs() < 1e-12 {
            let (ka, kb) = series(cos2_alpha);
            let m = B * ka * (sigma - d_sigma(kb, s, c, c2m));
            return (m, x.atan2(y).to_degrees().rem_euclid(360.0));
        }
    }
    let (km, deg) = crate::geo::distance_bearing(a, b);
    (km * 1000.0, deg)
}

/// Metres from p to the straight line a-b, taking the ground around p as flat.
fn to_segment(p: LatLon, a: LatLon, b: LatLon) -> f64 {
    let k = p.lat.to_radians().cos() * 111_320.0;
    let flat = |q: LatLon| {
        let d = (q.lon - p.lon + 180.0).rem_euclid(360.0) - 180.0;
        (d * k, (q.lat - p.lat) * 110_574.0)
    };
    let ((ax, ay), (bx, by)) = (flat(a), flat(b));
    let (dx, dy) = (bx - ax, by - ay);
    let len2 = dx * dx + dy * dy;
    let t = match len2 {
        0.0 => 0.0,
        _ => (-(ax * dx + ay * dy) / len2).clamp(0.0, 1.0),
    };
    (ax + t * dx).hypot(ay + t * dy)
}

// ------------------------------------------------------------------------------------------------
// Outlines: rings whose first point is not repeated

/// One corner, or a circle or arc, of a published definition.
struct Vertex {
    kind: String,
    at: Option<LatLon>,
    centre: Option<LatLon>,
    radius: f64,
}

type Shape = Result<Vec<LatLon>, String>;

/// Degrees between points on an arc, so that it is at most 5 m from the true one.
fn step(radius: f64) -> f64 {
    let x = 1.0 - 5.0 / radius;
    let s = if x <= 0.0 {
        3.0
    } else {
        2.0 * x.acos().to_degrees()
    };
    s.clamp(0.5, 3.0)
}

fn build(def: &[Vertex]) -> Shape {
    let radius = |v: &Vertex| {
        let ok = v.radius > 0.0 && v.radius <= 2000.0 * NM;
        ok.then_some(v.radius).ok_or("bad radius")
    };
    if let [v] = def {
        if v.kind == "CIR" {
            let c = v.at.ok_or("circle without a centre")?;
            let r = radius(v)?;
            let n = (360.0 / step(r)).ceil() as usize;
            let on = |i| destination(c, 360.0 * i as f64 / n as f64, r);
            return Ok((0..n).map(on).collect());
        }
    }
    let n = def.len();
    let mut ring = Vec::new();
    for (i, v) in def.iter().enumerate() {
        match v.kind.as_str() {
            "GRC" => ring.push(v.at.ok_or("corner without a position")?),
            // an arc from the corner before it to the one after
            "CWA" | "CCA" => {
                let corner = |j: usize| {
                    let v = &def[j % n];
                    v.at.filter(|_| v.kind == "GRC").ok_or("arc without an end")
                };
                let (a, b) = (corner(i + n - 1)?, corner(i + 1)?);
                let c = v.centre.ok_or("arc without a centre")?;
                let r = radius(v)?;
                let (a, b) = (inverse(c, a).1, inverse(c, b).1);
                let sign = if v.kind == "CWA" { 1.0 } else { -1.0 };
                let sweep = match ((b - a) * sign).rem_euclid(360.0) {
                    0.0 => 360.0,
                    s => s,
                };
                let k = (sweep / step(r)).ceil().max(2.0) as usize;
                ring.extend(
                    (1..k).map(|i| destination(c, a + sign * sweep * i as f64 / k as f64, r)),
                );
            }
            k => return Err(format!("unknown kind of corner {k:?}")),
        }
    }
    close(ring)
}

/// Drop repeated points, and split long edges so that they follow the ground.
fn close(mut ring: Vec<LatLon>) -> Shape {
    ring.dedup();
    if ring.len() > 1 && ring.first() == ring.last() {
        ring.pop();
    }
    if ring.len() < 3 {
        return Err("fewer than 3 points".into());
    }
    let mut out = Vec::with_capacity(ring.len());
    for (i, &a) in ring.iter().enumerate() {
        out.push(a);
        let (m, az) = inverse(a, ring[(i + 1) % ring.len()]);
        let n = (m / MAX_EDGE).ceil() as usize;
        out.extend((1..n).map(|k| destination(a, az, m * k as f64 / n as f64)));
    }
    Ok(out)
}

/// The most two outlines are apart, metres.
fn apart(a: &[LatLon], b: &[LatLon]) -> f64 {
    let one_way = |from: &[LatLon], to: &[LatLon]| {
        let nearest = |p: &LatLon| {
            (0..to.len())
                .map(|i| to_segment(*p, to[i], to[(i + 1) % to.len()]))
                .fold(f64::MAX, f64::min)
        };
        from.iter().map(nearest).fold(0.0, f64::max)
    };
    one_way(a, b).max(one_way(b, a))
}

/// How far apart they may be: the FAA draws circles with 36 points, a little inside.
fn tolerance(ring: &[LatLon]) -> f64 {
    let edge = |f: fn(f64, f64) -> f64, lat0, lon0| {
        ring.iter()
            .fold((lat0, lon0), |(a, b), p| (f(a, p.lat), f(b, p.lon)))
    };
    let (lo, hi) = (edge(f64::min, 90.0, 180.0), edge(f64::max, -90.0, -180.0));
    let p = |(lat, lon)| LatLon { lat, lon };
    100.0 + 0.015 * inverse(p(lo), p(hi)).0
}

// ------------------------------------------------------------------------------------------------
// The file

/// One area, with its own altitudes and times.
#[derive(Clone, Debug)]
pub struct Area {
    pub name: String,
    pub floor: Altitude,
    pub ceiling: Altitude,
    pub schedule: Schedule,
    /// A ring whose first point is not repeated; empty if there is none.
    pub outline: Vec<LatLon>,
    /// Anything to know about the outline.
    pub note: String,
}

#[derive(Clone, Debug)]
pub struct Tfr {
    /// "6/4199"
    pub id: String,
    pub category: Category,
    pub place: String,
    /// The NOTAM as published.
    pub text: String,
    pub areas: Vec<Area>,
    /// What couldn't be read for certain.
    pub warnings: Vec<String>,
}

impl Tfr {
    pub fn state(&self, t: i64) -> State {
        let s: Vec<State> = self.areas.iter().map(|a| a.schedule.state(t)).collect();
        [State::Active, State::Between, State::Pending]
            .into_iter()
            .find(|x| s.contains(x))
            .unwrap_or(State::Ended)
    }

    /// While active, when no area is active any more; else when one next is. None for never.
    pub fn next_change(&self, t: i64) -> Option<i64> {
        let all = |t| self.areas.iter().flat_map(move |a| a.schedule.stretches(t));
        if self.state(t) != State::Active {
            return all(t).map(|s| s.0).filter(|&s| s > t).min();
        }
        let mut end = t;
        // follow areas and windows that touch or overlap
        for _ in 0..1000 {
            match all(end).filter(|s| s.0 <= end).map(|s| s.1).max() {
                Some(FOREVER) => return None,
                Some(e) => end = e,
                None => break,
            }
        }
        Some(end)
    }
}

/// The elements of a file, for finding things by name.
struct Doc {
    all: Vec<Element>,
    children: Vec<Vec<usize>>,
}

impl Doc {
    fn kids<'a>(&'a self, e: usize, name: &'a str) -> impl Iterator<Item = usize> + 'a {
        let v = self.children[e].iter().copied();
        v.filter(move |&c| self.all[c].name == name)
    }
    /// The text at a path below an element, if it says anything.
    fn text(&self, e: usize, path: &str) -> Option<&str> {
        let at = path.split('/').try_fold(e, |e, n| self.kids(e, n).next())?;
        Some(self.all[at].text.trim()).filter(|t| !t.is_empty())
    }
    fn say(&self, e: usize, path: &str) -> &str {
        self.text(e, path).unwrap_or("")
    }
    fn inside(&self, mut e: usize, of: usize) -> bool {
        while e > of {
            e = self.all[e].parent;
        }
        e == of
    }
    /// Everything with a name anywhere below an element.
    fn below<'a>(&'a self, of: usize, name: &'a str) -> impl Iterator<Item = usize> + 'a {
        (of + 1..self.all.len()).filter(move |&i| self.all[i].name == name && self.inside(i, of))
    }
}

/// Read a detail file, which must be for the NOTAM `id`. `list_type` is its type in the list.
pub fn parse(file: &[u8], id: &str, list_type: &str) -> Result<Tfr, String> {
    if file.len() > MAX_FILE {
        return Err("file too large".into());
    }
    let xml = std::str::from_utf8(file).map_err(|_| "not UTF-8 text")?;
    let all = elements(xml, 200_000).ok_or("malformed XML")?;
    let mut children = vec![Vec::new(); all.len()];
    for (i, e) in all.iter().enumerate().skip(1) {
        children[e.parent].push(i);
    }
    let d = Doc { all, children };
    if d.all.first().is_none_or(|e| e.name != "XNOTAM-Update") {
        return Err("not an FAA TFR file".into());
    }
    let not = d.below(0, "Not").next().ok_or("no NOTAM in the file")?;
    let (year, seq) = (
        d.say(not, "NotUid/dateIndexYear"),
        d.say(not, "NotUid/noSeqNo"),
    );
    let found = format!("{}/{seq}", year.chars().last().unwrap_or(' '));
    if notam_id(&found).is_none() || notam_id(&found) != notam_id(id) {
        return Err(format!("the file is for NOTAM {found}"));
    }

    let mut warnings = Vec::new();
    // no start: in effect already; no end: no expiry
    let mut when = |path, none, what: &str| match d.text(not, path) {
        None => none,
        Some(s) => time(s).unwrap_or_else(|| {
            warnings.push(format!("{what} time unreadable; taken as in effect."));
            none
        }),
    };
    let start = when("dateEffective", 0, "Start");
    let end = when("dateExpire", FOREVER, "End");
    let text = d
        .text(not, "txtDescrUSNS")
        .or_else(|| d.text(not, "txtDescrTraditional"));
    if text.is_none() {
        warnings.push("The FAA file has no NOTAM text.".into());
    }
    let place = [
        d.say(not, "AffLocGroup/txtNameCity"),
        d.say(not, "AffLocGroup/txtNameUSState"),
    ];
    let place = place.map(str::trim).into_iter().filter(|s| !s.is_empty());
    let mut place = place.collect::<Vec<_>>().join(", ");
    if place.is_empty() {
        place = d.say(not, "codeFacility").into();
    }

    let tfr = d.below(not, "TfrNot").next();
    let zone = zone_minutes(d.say(not, "codeTimeZone"));
    let mut areas = tfr.map_or(Vec::new(), |t| {
        areas(&d, t, (start, end), zone, &mut warnings)
    });
    if areas.is_empty() {
        let period = Period {
            start,
            end,
            daily: None,
        };
        areas.push(Area {
            name: String::new(),
            floor: Altitude::Unknown,
            ceiling: Altitude::Unknown,
            schedule: Schedule {
                periods: vec![period],
                uncertain: false,
            },
            outline: Vec::new(),
            note: "No areas in the FAA's data. Read the NOTAM.".into(),
        });
    }
    Ok(Tfr {
        id: id.trim().into(),
        category: Category::of(tfr.map_or("", |t| d.say(t, "codeType")), list_type),
        place,
        text: text.unwrap_or("").into(),
        areas,
        warnings,
    })
}

fn areas(
    d: &Doc,
    tfr: usize,
    whole: (i64, i64),
    zone: Option<i64>,
    warnings: &mut Vec<String>,
) -> Vec<Area> {
    let with_id = |name, id: &'static str, want: &str| {
        // the last one, should an id be used twice
        d.below(tfr, name)
            .filter(|&e| d.text(e, id) == Some(want))
            .last()
    };
    let mut out = Vec::new();
    for a in d.below(tfr, "aseTFRArea") {
        let id = d.say(a, "AseUid/codeId");
        let name = d.say(a, "txtName").to_string();
        let label = if name.is_empty() { "area" } else { &name };
        let altitude = |end: &str| {
            let get = |k: &str| d.say(a, &format!("{k}DistVer{end}"));
            Altitude::read(get("code"), get("val"), get("uom"))
        };
        let (floor, ceiling) = (altitude("Lower"), altitude("Upper"));
        if [floor, ceiling].contains(&Altitude::Unknown) {
            warnings.push(format!("Altitudes of {label} unreadable; read the NOTAM."));
        }
        let schedule = schedule(d, a, whole, zone);
        if schedule.uncertain {
            warnings.push(format!(
                "Times of {label} partly unreadable; shown as active throughout. Read the NOTAM."
            ));
        }

        // the published definition, and the outline the FAA worked out from it
        let links: Vec<usize> = d
            .below(tfr, "Aac")
            .filter(|&l| d.text(l, "AacUid/AseUidChi/codeId") == Some(id))
            .collect();
        let def = match links[..] {
            [] => None,
            [l] if d.say(l, "codeType") == "BOM" && d.say(l, "codeOpr") == "BASE" => {
                let shape = d
                    .text(l, "AacUid/AseUidPar/codeId")
                    .and_then(|p| with_id("aseShapes", "AseUid/codeId", p));
                Some(
                    shape
                        .ok_or("shape missing".into())
                        .and_then(|s| definition(d, s)),
                )
            }
            _ => Some(Err("combined shapes".into())),
        };
        let faa = with_id("abdMergedArea", "AbdUid/AseUid/codeId", id).map(|m| faa_outline(d, m));
        let (outline, note, warn) = choose(def, faa);
        if warn {
            warnings.push(format!("{label}: {note}"));
        }
        out.push(Area {
            name,
            floor,
            ceiling,
            schedule,
            outline,
            note,
        });
    }
    out
}

/// The outline to show, what to say about it, and whether that is a warning.
fn choose(def: Option<Shape>, faa: Option<Shape>) -> (Vec<LatLon>, String, bool) {
    match (def, faa) {
        (Some(Ok(def)), Some(Ok(faa))) => {
            let m = apart(&def, &faa);
            if m <= tolerance(&def) {
                return (def, String::new(), false);
            }
            let s = format!("Definition and FAA outline differ by {m:.0} m; FAA outline shown.");
            (faa, s, true)
        }
        (Some(Ok(def)), Some(Err(e))) => (def, format!("FAA outline unreadable ({e})."), false),
        (Some(Ok(def)), None) => (def, String::new(), false),
        (Some(Err(e)), Some(Ok(faa))) => {
            let s = format!("Definition not usable ({e}); FAA outline shown.");
            (faa, s, true)
        }
        (None, Some(Ok(faa))) => (faa, String::new(), false),
        (None, None) => {
            let s = "No outline in the FAA's data. Read the NOTAM for the area.";
            (Vec::new(), s.into(), false)
        }
        (Some(Err(e)), _) | (None, Some(Err(e))) => {
            let s = format!("Outline unreadable ({e}). Read the NOTAM for the area.");
            (Vec::new(), s, true)
        }
    }
}

fn definition(d: &Doc, shape: usize) -> Shape {
    let abd = d
        .below(shape, "Abd")
        .next()
        .ok_or("shape without a boundary")?;
    let v: Vec<Vertex> = d
        .kids(abd, "Avx")
        .map(|v| {
            let unit = match d.say(v, "uomRadiusArc").to_uppercase().as_str() {
                "NM" => NM,
                "KM" => 1000.0,
                "M" => 1.0,
                "FT" => 0.3048,
                "MI" => 1609.344,
                _ => f64::NAN,
            };
            Vertex {
                kind: d.say(v, "codeType").to_uppercase(),
                at: point(d.say(v, "geoLat"), d.say(v, "geoLong")),
                centre: point(d.say(v, "geoLatArc"), d.say(v, "geoLongArc")),
                radius: d.say(v, "valRadiusArc").parse().unwrap_or(f64::NAN) * unit,
            }
        })
        .collect();
    build(&v)
}

fn faa_outline(d: &Doc, merged: usize) -> Shape {
    let pts: Option<Vec<LatLon>> = d
        .kids(merged, "Avx")
        .map(|v| {
            let p = point(d.say(v, "geoLat"), d.say(v, "geoLong"));
            p.filter(|_| d.say(v, "codeType") == "GRC")
        })
        .collect();
    close(pts.ok_or("bad point")?)
}

/// "43.31723864N", "075.40694444W"; anything else is refused.
fn point(lat: &str, lon: &str) -> Option<LatLon> {
    let read = |s: &str, plus, minus, most: f64| {
        let (n, sign) = match (s.strip_suffix(plus), s.strip_suffix(minus)) {
            (Some(n), _) => (n, 1.0),
            (_, Some(n)) => (n, -1.0),
            _ => return None,
        };
        let n = n.trim();
        if !n.starts_with(|c: char| c.is_ascii_digit())
            || !n.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        {
            return None;
        }
        n.parse().ok().filter(|v| *v <= most).map(|v: f64| v * sign)
    };
    Some(LatLon {
        lat: read(lat, 'N', 'S', 90.0)?,
        lon: read(lon, 'E', 'W', 180.0)?,
    })
}

fn schedule(d: &Doc, area: usize, whole: (i64, i64), zone: Option<i64>) -> Schedule {
    let mut uncertain = false;
    let mut days = 0;
    for c in d.kids(area, "dayCode") {
        const NAMES: [&str; 7] = [
            "MONDAY",
            "TUESDAY",
            "WEDNESDAY",
            "THURSDAY",
            "FRIDAY",
            "SATURDAY",
            "SUNDAY",
        ];
        let s = d.all[c].text.trim().to_uppercase();
        match NAMES.iter().position(|n| s.len() >= 3 && n.starts_with(&s)) {
            _ if s == "DAILY" => {}
            Some(i) => days |= 1 << i,
            None => uncertain = true,
        }
    }
    let mut periods = Vec::new();
    for g in d.kids(area, "ScheduleGroup") {
        let when = |k, none| d.text(g, k).map_or(Some(none), time);
        let (Some(start), Some(end)) =
            (when("dateEffective", whole.0), when("dateExpire", whole.1))
        else {
            uncertain = true;
            continue;
        };
        if end <= start {
            uncertain = true;
            continue;
        }
        let mut daily = None;
        if d.say(g, "isTimeSeparate").eq_ignore_ascii_case("TRUE") {
            // only the time of day counts in these; their dates mean nothing
            let minute = |k| Some(time(d.text(g, k)?)?.rem_euclid(DAY) / MIN);
            match (minute("startTime"), minute("endTime")) {
                (Some(a), Some(b)) if a == b => {}
                (Some(from), Some(to)) => {
                    uncertain |= days != 0 && zone.is_none();
                    daily = Some(Daily {
                        from,
                        to,
                        days,
                        zone: zone.unwrap_or(0),
                    });
                }
                _ => uncertain = true,
            }
        }
        periods.push(Period { start, end, daily });
    }
    if periods.is_empty() || uncertain {
        // the NOTAM's own times too, so that nothing left out makes the area look ended
        periods.push(Period {
            start: whole.0,
            end: whole.1,
            daily: None,
        });
    }
    Schedule { periods, uncertain }
}

/// The FAA's names for time zones, minutes from UTC.
fn zone_minutes(s: &str) -> Option<i64> {
    let h = match s.trim().to_uppercase().as_str() {
        "UTC" | "GMT" | "Z" => 0,
        "AST" | "EDT" => -4,
        "EST" | "CDT" => -5,
        "CST" | "MDT" => -6,
        "MST" | "PDT" => -7,
        "PST" | "AKDT" => -8,
        "AKST" => -9,
        "HST" => -10,
        "SST" => -11,
        "CHST" => 10,
        _ => return None,
    };
    Some(h * 60)
}

/// "2026-11-02T14:15:00" (UTC) as Unix milliseconds.
pub fn time(s: &str) -> Option<i64> {
    let s = s.trim();
    let s = s.strip_suffix('Z').unwrap_or(s);
    let b = s.as_bytes();
    let shape = b"0000-00-00T00:00:00";
    let n = b.len().min(shape.len());
    let fits = (b.iter().zip(shape)).all(|(c, k)| match k {
        b'0' => c.is_ascii_digit(),
        k => c == k,
    });
    let fraction = b.get(19..).unwrap_or_default();
    let whole = fraction.is_empty()
        || (fraction.len() > 1
            && fraction[0] == b'.'
            && fraction[1..].iter().all(u8::is_ascii_digit));
    if !fits || !matches!(n, 16 | 19) || !whole {
        return None;
    }
    let num = |a: usize, z: usize| s.get(a..z)?.parse::<i64>().ok();
    let (y, m, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (h, mi, sec) = (num(11, 13)?, num(14, 16)?, num(17, 19).unwrap_or(0));
    if !(1990..=2200).contains(&y) || !(1..=12).contains(&m) || h > 23 || mi > 59 || sec > 59 {
        return None;
    }
    let days = |y: i64, m: i64, d: i64| {
        // days-from-civil (H. Hinnant)
        let y = y - i64::from(m <= 2);
        let yoe = y.rem_euclid(400);
        let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
        y.div_euclid(400) * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
    };
    let first = days(y, m, 1);
    let next = if m == 12 {
        days(y + 1, 1, 1)
    } else {
        days(y, m + 1, 1)
    };
    if d < 1 || first + d > next {
        return None;
    }
    Some((((first + d - 1) * 24 + h) * 60 + mi) * MIN + sec * 1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(id: &str) -> Vec<u8> {
        let name = format!("tests/tfr/detail_{}.xml", id.replace('/', "_"));
        std::fs::read(name).unwrap()
    }
    fn tfr(id: &str) -> Tfr {
        let t = parse(&file(id), id, "").unwrap();
        assert!(t.warnings.is_empty(), "{:?}", t.warnings);
        t
    }
    fn t(s: &str) -> i64 {
        time(s).unwrap()
    }
    fn range(a: &Area) -> String {
        format!("{}-{}", a.floor, a.ceiling)
    }
    use State::*;

    // Expected values are TFR-TAK's, checked by hand there against the NOTAM text.

    #[test]
    fn circle() {
        let r = tfr("6/4199");
        assert_eq!(
            (r.category, r.place.as_str()),
            (Category::Vip, "Rome, NEW YORK")
        );
        assert_eq!(range(&r.areas[0]), "SFC-4,999 ft AGL");
        // 5 nm around 431402N0752425W
        let c = LatLon {
            lat: 43.0 + 14.0 / 60.0 + 2.0 / 3600.0,
            lon: -(75.0 + 24.0 / 60.0 + 25.0 / 3600.0),
        };
        for p in &r.areas[0].outline {
            assert!((inverse(c, *p).0 - 5.0 * NM).abs() < 25.0);
        }
        for (at, s) in [
            ("2026-11-02T14:14", Pending),
            ("2026-11-02T14:15", Active),
            ("2026-11-02T18:14", Active),
            ("2026-11-02T18:15", Ended),
        ] {
            assert_eq!(r.state(t(at)), s, "{at}");
        }
    }

    #[test]
    fn daily_window_across_midnight() {
        let r = tfr("6/4313");
        assert_eq!((r.category, r.areas.len()), (Category::Security, 4));
        assert_eq!(range(&r.areas[1]), "1,700 ft MSL-14,000 ft MSL");
        for (at, s) in [
            ("2026-11-02T11:59", Pending),
            ("2026-11-02T12:00", Active),
            ("2026-11-03T05:59", Active),
            ("2026-11-03T06:00", Between),
            ("2026-11-06T23:00", Active),
            ("2026-11-07T06:00", Ended),
        ] {
            assert_eq!(r.state(t(at)), s, "{at}");
        }
        let next = |at| r.next_change(t(at));
        assert_eq!(next("2026-11-03T06:00"), Some(t("2026-11-03T12:00")));
        assert_eq!(next("2026-11-02T20:00"), Some(t("2026-11-03T06:00")));
        // dates in the daily times are junk, and are ignored
        let r = tfr("6/4687");
        assert_eq!(r.state(t("2026-11-04T12:00")), Pending);
        assert_eq!(r.state(t("2026-11-08T11:00")), Active);
        assert_eq!(
            r.next_change(t("2026-11-08T18:00")),
            Some(t("2026-11-09T11:00"))
        );
        assert_eq!(range(&r.areas[0]), "SFC-FL250");
    }

    #[test]
    fn days_of_the_week() {
        let r = tfr("6/2481");
        let area = |n: &str| r.areas.iter().find(|a| a.name == n).unwrap();
        let e = area("Area E"); // Tuesday, Thursday, Saturday 1100-1300Z
        assert_eq!(range(e), "1,000 ft AGL-2,600 ft AGL");
        assert_eq!(e.schedule.state(t("2026-11-03T11:00")), Active);
        assert_eq!(e.schedule.state(t("2026-11-03T13:00")), Between);
        assert_eq!(e.schedule.state(t("2026-11-04T12:00")), Between);
        let next = e.schedule.stretches(t("2026-11-04T12:00"))[0].0;
        assert_eq!(next, t("2026-11-05T11:00"));
        assert_eq!(range(area("D FL320")), "FL320-FL430");
        // the whole is active until its last area ends
        assert_eq!(
            r.next_change(t("2026-11-02T20:00")),
            Some(t("2027-03-14T13:00"))
        );
        // "Monday 0100-0500Z", which is Sunday evening in California: either day counts
        let daily = Some(Daily {
            from: 60,
            to: 300,
            days: 1,
            zone: -420,
        });
        let p = Period {
            start: t("2026-11-01T00:00"),
            end: t("2026-11-30T00:00"),
            daily,
        };
        let s = Schedule {
            periods: vec![p],
            uncertain: false,
        };
        assert_eq!(s.state(t("2026-11-02T02:00")), Active);
        assert_eq!(s.state(t("2026-11-03T02:00")), Active);
        assert_eq!(s.state(t("2026-11-04T02:00")), Between);
    }

    #[test]
    fn several_periods_and_doubtful_ones() {
        let r = tfr("6/4028");
        assert_eq!(r.category, Category::Sports);
        assert_eq!(r.state(t("2026-11-05T15:00")), Active);
        assert_eq!(r.state(t("2026-11-05T22:00")), Between);
        assert_eq!(
            r.next_change(t("2026-11-05T22:00")),
            Some(t("2026-11-06T14:30"))
        );
        // the last period's end made unreadable: active until the NOTAM ends, with a warning
        let s = String::from_utf8(file("6/4028")).unwrap();
        let end = "<dateExpire>2026-11-07T22:00:00";
        let i = s.rfind(end).unwrap() + end.len();
        let s = format!("{}-05:00{}", &s[..i], &s[i..]);
        let r = parse(s.as_bytes(), "6/4028", "").unwrap();
        assert!(r.areas[0].schedule.uncertain && !r.warnings.is_empty());
        assert_eq!(r.state(t("2026-11-07T18:00")), Active);
        assert_eq!(r.state(t("2026-11-07T22:00")), Ended);
    }

    #[test]
    fn missing_parts() {
        // nationwide, with no graphic and no end
        let r = tfr("0/0367");
        assert!(r.areas.iter().all(|a| a.outline.is_empty()));
        assert!(r.text.starts_with("!FDC 0/0367"));
        assert_eq!(r.state(t("2026-11-02T12:00")), Active);
        assert_eq!(r.next_change(t("2026-11-02T12:00")), None);
        // no start: in effect already
        let r = tfr("6/5945");
        assert_eq!(r.state(t("2026-11-02T12:00")), Active);
        assert_eq!(r.state(t("2027-04-01T03:59")), Ended);
    }

    #[test]
    fn bad_files_are_refused() {
        let full = file("6/4199");
        assert!(parse(&full, "6/4313", "").is_err(), "another NOTAM");
        assert!(parse(&full[..full.len() / 2], "6/4199", "").is_err());
        assert!(parse(b"<html><body>Not Found</body></html>", "6/4199", "").is_err());
        assert!(parse(b"<!DOCTYPE x><XNOTAM-Update/>", "6/4199", "").is_err());
        assert!(parse(b"", "6/4199", "").is_err());
        for s in [
            "2026-02-30T00:00",
            "2026-11-02",
            "2026-11-02T24:00",
            "2026-11-02T10:00+01:00",
        ] {
            assert_eq!(time(s), None, "{s}");
        }
        assert_eq!(time("2026-11-02T00:00:00.5Z"), Some(1_793_577_600_000));
        assert_eq!(
            (notam_id("6/0100"), notam_id("6/../1")),
            (Some((6, 100)), None)
        );
        assert_eq!(point("91N", "10W"), None);
        assert_eq!(point("-1N", "10W"), None);
    }

    #[test]
    fn definition_that_disagrees_gives_way_to_the_faa_outline() {
        let s = String::from_utf8(file("6/4199")).unwrap();
        assert!(s.contains("<valRadiusArc>5.0<"));
        let s = s.replace("<valRadiusArc>5.0<", "<valRadiusArc>8.0<");
        let r = parse(s.as_bytes(), "6/4199", "").unwrap();
        assert!(r.warnings[0].contains("differ"), "{:?}", r.warnings);
        let c = LatLon {
            lat: 43.2339,
            lon: -75.4069,
        };
        assert!(r.areas[0]
            .outline
            .iter()
            .all(|p| inverse(c, *p).0 < 5.1 * NM));
    }

    /// Every sample in TFR-TAK's repository: TFR_DIR=.../fixtures
    #[test]
    #[ignore]
    fn all_samples() {
        let dir = std::env::var("TFR_DIR").unwrap();
        let (mut areas, mut drawn, mut files) = (0, 0, 0);
        for day in ["2026-11-02", "2026-11-03"] {
            for f in std::fs::read_dir(format!("{dir}/{day}/xml")).unwrap() {
                let p = f.unwrap().path();
                let name = p.file_stem().unwrap().to_str().unwrap();
                let id = name.trim_start_matches("detail_").replace('_', "/");
                let r = parse(&std::fs::read(&p).unwrap(), &id, "").unwrap();
                assert!(
                    r.warnings.is_empty() && !r.text.is_empty(),
                    "{id} {:?}",
                    r.warnings
                );
                if day == "2026-11-02" {
                    files += 1;
                    areas += r.areas.len();
                    drawn += r.areas.iter().filter(|a| !a.outline.is_empty()).count();
                }
            }
        }
        assert_eq!((files, areas, drawn), (54, 65, 50));
    }
}
