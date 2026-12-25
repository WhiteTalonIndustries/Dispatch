// SPDX-License-Identifier: GPL-3.0-or-later
//! Night light planning: twilight, moonrise and moonset, moon phase, natural light on the ground
//! and shadows, for one place and night. Worked out on this computer; nothing is downloaded.
//!
//! Ported from Illum-TAK (S2 Underground, used with permission). Sun and moon: Jean Meeus,
//! "Astronomical Algorithms", 2nd ed., chapters 12, 22, 25, 47, 48. Light: U.S. Naval Observatory
//! Circular 171 (Janiczek and DeYoung, 1987, public domain). Not ported: terrain masking and the
//! time zone map, so the ground is taken as flat and times are UTC or the zone by longitude.

use std::f64::consts::PI;

const D2R: f64 = PI / 180.0;
const R2D: f64 = 180.0 / PI;
const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;
/// Sun's centre at sunrise and sunset, and at nautical twilight.
const SUN_RISESET: f64 = -0.8333;
const CIVIL: f64 = -6.0;
const NAUTICAL: f64 = -12.0;
const REFRACTION: f64 = 0.5667;
const MEAN_MOON_KM: f64 = 384_400.0;
/// Least moonlight that casts a usable shadow, lux.
const CAST_MIN_LUX: f64 = 0.001;
const STEP: i64 = 5 * 60_000;

/// Meeus table 47.A: D, M, M', F, longitude (1e-6 deg), distance (1e-3 km).
#[rustfmt::skip]
const LR: [[f64; 6]; 60] = [
    [0.0, 0.0, 1.0, 0.0, 6288774.0, -20905355.0],
    [2.0, 0.0, -1.0, 0.0, 1274027.0, -3699111.0],
    [2.0, 0.0, 0.0, 0.0, 658314.0, -2955968.0],
    [0.0, 0.0, 2.0, 0.0, 213618.0, -569925.0],
    [0.0, 1.0, 0.0, 0.0, -185116.0, 48888.0],
    [0.0, 0.0, 0.0, 2.0, -114332.0, -3149.0],
    [2.0, 0.0, -2.0, 0.0, 58793.0, 246158.0],
    [2.0, -1.0, -1.0, 0.0, 57066.0, -152138.0],
    [2.0, 0.0, 1.0, 0.0, 53322.0, -170733.0],
    [2.0, -1.0, 0.0, 0.0, 45758.0, -204586.0],
    [0.0, 1.0, -1.0, 0.0, -40923.0, -129620.0],
    [1.0, 0.0, 0.0, 0.0, -34720.0, 108743.0],
    [0.0, 1.0, 1.0, 0.0, -30383.0, 104755.0],
    [2.0, 0.0, 0.0, -2.0, 15327.0, 10321.0],
    [0.0, 0.0, 1.0, 2.0, -12528.0, 0.0],
    [0.0, 0.0, 1.0, -2.0, 10980.0, 79661.0],
    [4.0, 0.0, -1.0, 0.0, 10675.0, -34782.0],
    [0.0, 0.0, 3.0, 0.0, 10034.0, -23210.0],
    [4.0, 0.0, -2.0, 0.0, 8548.0, -21636.0],
    [2.0, 1.0, -1.0, 0.0, -7888.0, 24208.0],
    [2.0, 1.0, 0.0, 0.0, -6766.0, 30824.0],
    [1.0, 0.0, -1.0, 0.0, -5163.0, -8379.0],
    [1.0, 1.0, 0.0, 0.0, 4987.0, -16675.0],
    [2.0, -1.0, 1.0, 0.0, 4036.0, -12831.0],
    [2.0, 0.0, 2.0, 0.0, 3994.0, -10445.0],
    [4.0, 0.0, 0.0, 0.0, 3861.0, -11650.0],
    [2.0, 0.0, -3.0, 0.0, 3665.0, 14403.0],
    [0.0, 1.0, -2.0, 0.0, -2689.0, -7003.0],
    [2.0, 0.0, -1.0, 2.0, -2602.0, 0.0],
    [2.0, -1.0, -2.0, 0.0, 2390.0, 10056.0],
    [1.0, 0.0, 1.0, 0.0, -2348.0, 6322.0],
    [2.0, -2.0, 0.0, 0.0, 2236.0, -9884.0],
    [0.0, 1.0, 2.0, 0.0, -2120.0, 5751.0],
    [0.0, 2.0, 0.0, 0.0, -2069.0, 0.0],
    [2.0, -2.0, -1.0, 0.0, 2048.0, -4950.0],
    [2.0, 0.0, 1.0, -2.0, -1773.0, 4130.0],
    [2.0, 0.0, 0.0, 2.0, -1595.0, 0.0],
    [4.0, -1.0, -1.0, 0.0, 1215.0, -3958.0],
    [0.0, 0.0, 2.0, 2.0, -1110.0, 0.0],
    [3.0, 0.0, -1.0, 0.0, -892.0, 3258.0],
    [2.0, 1.0, 1.0, 0.0, -810.0, 2616.0],
    [4.0, -1.0, -2.0, 0.0, 759.0, -1897.0],
    [0.0, 2.0, -1.0, 0.0, -713.0, -2117.0],
    [2.0, 2.0, -1.0, 0.0, -700.0, 2354.0],
    [2.0, 1.0, -2.0, 0.0, 691.0, 0.0],
    [2.0, -1.0, 0.0, -2.0, 596.0, 0.0],
    [4.0, 0.0, 1.0, 0.0, 549.0, -1423.0],
    [0.0, 0.0, 4.0, 0.0, 537.0, -1117.0],
    [4.0, -1.0, 0.0, 0.0, 520.0, -1571.0],
    [1.0, 0.0, -2.0, 0.0, -487.0, -1739.0],
    [2.0, 1.0, 0.0, -2.0, -399.0, 0.0],
    [0.0, 0.0, 2.0, -2.0, -381.0, -4421.0],
    [1.0, 1.0, 1.0, 0.0, 351.0, 0.0],
    [3.0, 0.0, -2.0, 0.0, -340.0, 0.0],
    [4.0, 0.0, -3.0, 0.0, 330.0, 0.0],
    [2.0, -1.0, 2.0, 0.0, 327.0, 0.0],
    [0.0, 2.0, 1.0, 0.0, -323.0, 1165.0],
    [1.0, 1.0, -1.0, 0.0, 299.0, 0.0],
    [2.0, 0.0, 3.0, 0.0, 294.0, 0.0],
    [2.0, 0.0, -1.0, -2.0, 0.0, 8752.0],
];

/// Meeus table 47.B: D, M, M', F, latitude (1e-6 deg).
#[rustfmt::skip]
const B: [[f64; 5]; 60] = [
    [0.0, 0.0, 0.0, 1.0, 5128122.0],
    [0.0, 0.0, 1.0, 1.0, 280602.0],
    [0.0, 0.0, 1.0, -1.0, 277693.0],
    [2.0, 0.0, 0.0, -1.0, 173237.0],
    [2.0, 0.0, -1.0, 1.0, 55413.0],
    [2.0, 0.0, -1.0, -1.0, 46271.0],
    [2.0, 0.0, 0.0, 1.0, 32573.0],
    [0.0, 0.0, 2.0, 1.0, 17198.0],
    [2.0, 0.0, 1.0, -1.0, 9266.0],
    [0.0, 0.0, 2.0, -1.0, 8822.0],
    [2.0, -1.0, 0.0, -1.0, 8216.0],
    [2.0, 0.0, -2.0, -1.0, 4324.0],
    [2.0, 0.0, 1.0, 1.0, 4200.0],
    [2.0, 1.0, 0.0, -1.0, -3359.0],
    [2.0, -1.0, -1.0, 1.0, 2463.0],
    [2.0, -1.0, 0.0, 1.0, 2211.0],
    [2.0, -1.0, -1.0, -1.0, 2065.0],
    [0.0, 1.0, -1.0, -1.0, -1870.0],
    [4.0, 0.0, -1.0, -1.0, 1828.0],
    [0.0, 1.0, 0.0, 1.0, -1794.0],
    [0.0, 0.0, 0.0, 3.0, -1749.0],
    [0.0, 1.0, -1.0, 1.0, -1565.0],
    [1.0, 0.0, 0.0, 1.0, -1491.0],
    [0.0, 1.0, 1.0, 1.0, -1475.0],
    [0.0, 1.0, 1.0, -1.0, -1410.0],
    [0.0, 1.0, 0.0, -1.0, -1344.0],
    [1.0, 0.0, 0.0, -1.0, -1335.0],
    [0.0, 0.0, 3.0, 1.0, 1107.0],
    [4.0, 0.0, 0.0, -1.0, 1021.0],
    [4.0, 0.0, -1.0, 1.0, 833.0],
    [0.0, 0.0, 1.0, -3.0, 777.0],
    [4.0, 0.0, -2.0, 1.0, 671.0],
    [2.0, 0.0, 0.0, -3.0, 607.0],
    [2.0, 0.0, 2.0, -1.0, 596.0],
    [2.0, -1.0, 1.0, -1.0, 491.0],
    [2.0, 0.0, -2.0, 1.0, -451.0],
    [0.0, 0.0, 3.0, -1.0, 439.0],
    [2.0, 0.0, 2.0, 1.0, 422.0],
    [2.0, 0.0, -3.0, -1.0, 421.0],
    [2.0, 1.0, -1.0, 1.0, -366.0],
    [2.0, 1.0, 0.0, 1.0, -351.0],
    [4.0, 0.0, 0.0, 1.0, 331.0],
    [2.0, -1.0, 1.0, 1.0, 315.0],
    [2.0, -2.0, 0.0, -1.0, 302.0],
    [0.0, 0.0, 1.0, 3.0, -283.0],
    [2.0, 1.0, 1.0, -1.0, -229.0],
    [1.0, 1.0, 0.0, -1.0, 223.0],
    [1.0, 1.0, 0.0, 1.0, 223.0],
    [0.0, 1.0, -2.0, -1.0, -220.0],
    [2.0, 1.0, -1.0, -1.0, -220.0],
    [1.0, 0.0, 1.0, 1.0, -185.0],
    [2.0, -1.0, -2.0, -1.0, 181.0],
    [0.0, 1.0, 2.0, 1.0, -177.0],
    [4.0, 0.0, -2.0, -1.0, 176.0],
    [4.0, -1.0, -1.0, -1.0, 166.0],
    [1.0, 0.0, 1.0, -1.0, -164.0],
    [4.0, 0.0, 1.0, -1.0, 132.0],
    [1.0, 0.0, -1.0, -1.0, -119.0],
    [4.0, -1.0, 0.0, -1.0, 115.0],
    [2.0, -2.0, 0.0, 1.0, 107.0],
];

fn norm360(d: f64) -> f64 {
    d.rem_euclid(360.0)
}

/// TT - UT in seconds (Espenak and Meeus).
fn delta_t(jd: f64) -> f64 {
    let y = 2000.0 + (jd - 2_451_545.0) / 365.25;
    let t = y - 2000.0;
    let u = (y - 1820.0) / 100.0;
    if (2005.0..2050.0).contains(&y) {
        62.92 + 0.32217 * t + 0.005589 * t * t
    } else if (2050.0..2150.0).contains(&y) {
        -20.0 + 32.0 * u * u - 0.5628 * (2150.0 - y)
    } else if (1986.0..2005.0).contains(&y) {
        63.86 + 0.3345 * t - 0.060374 * t * t + 0.0017275 * t * t * t
    } else {
        -20.0 + 32.0 * u * u
    }
}

/// Apparent position seen from the Earth's centre: radians, km, and ecliptic longitude in degrees.
struct Body {
    ra: f64,
    dec: f64,
    km: f64,
    lon: f64,
}

/// (nutation in longitude in degrees, true obliquity in radians)
fn nutation(t: f64) -> (f64, f64) {
    let om = (125.04452 - 1934.136261 * t) * D2R;
    let ls = (280.4665 + 36000.7698 * t) * D2R;
    let lm = (218.3165 + 481267.8813 * t) * D2R;
    let dpsi = -17.20 * om.sin() - 1.32 * (2.0 * ls).sin() - 0.23 * (2.0 * lm).sin()
        + 0.21 * (2.0 * om).sin();
    let deps = 9.20 * om.cos() + 0.57 * (2.0 * ls).cos() + 0.10 * (2.0 * lm).cos()
        - 0.09 * (2.0 * om).cos();
    let eps0 = 84381.448 - 46.8150 * t - 0.00059 * t * t + 0.001813 * t * t * t;
    (dpsi / 3600.0, (eps0 + deps) / 3600.0 * D2R)
}

fn sun(t: f64, (dpsi, eps): (f64, f64)) -> Body {
    let l0 = 280.46646 + 36000.76983 * t + 0.0003032 * t * t;
    let m = 357.52911 + 35999.05029 * t - 0.0001537 * t * t;
    let e = 0.016708634 - 0.000042037 * t - 0.0000001267 * t * t;
    let mr = m * D2R;
    let c = (1.914602 - 0.004817 * t - 0.000014 * t * t) * mr.sin()
        + (0.019993 - 0.000101 * t) * (2.0 * mr).sin()
        + 0.000289 * (3.0 * mr).sin();
    let r = 1.000001018 * (1.0 - e * e) / (1.0 + e * ((m + c) * D2R).cos());
    let lon = l0 + c + dpsi - 0.005691611 / r;
    let lr = lon * D2R;
    Body {
        ra: (eps.cos() * lr.sin()).atan2(lr.cos()),
        dec: (eps.sin() * lr.sin()).asin(),
        km: r * 149_597_870.7,
        lon: norm360(lon),
    }
}

fn moon(t: f64, (dpsi, eps): (f64, f64)) -> Body {
    let (t2, t3) = (t * t, t * t * t);
    let t4 = t3 * t;
    let lp = 218.3164477 + 481267.88123421 * t - 0.0015786 * t2 + t3 / 538841.0 - t4 / 65194000.0;
    let d = 297.8501921 + 445267.1114034 * t - 0.0018819 * t2 + t3 / 545868.0 - t4 / 113065000.0;
    let m = 357.5291092 + 35999.0502909 * t - 0.0001536 * t2 + t3 / 24490000.0;
    let mp = 134.9633964 + 477198.8675055 * t + 0.0087414 * t2 + t3 / 69699.0 - t4 / 14712000.0;
    let f = 93.2720950 + 483202.0175233 * t - 0.0036539 * t2 - t3 / 3526000.0 + t4 / 863310000.0;
    let e = 1.0 - 0.002516 * t - 0.0000074 * t2;
    let rad = |x: f64| norm360(x) * D2R;
    let (d, m, mp, f, lpr) = (rad(d), rad(m), rad(mp), rad(f), rad(lp));
    let a1 = rad(119.75 + 131.849 * t);
    let a2 = rad(53.09 + 479264.290 * t);
    let a3 = rad(313.45 + 481266.484 * t);
    let arg = |k: &[f64]| k[0] * d + k[1] * m + k[2] * mp + k[3] * f;
    let ecc = |k: &[f64]| e.powi(k[1].abs() as i32);
    let (mut sl, mut sr, mut sb) = (0.0, 0.0, 0.0);
    for k in &LR {
        sl += ecc(k) * k[4] * arg(k).sin();
        sr += ecc(k) * k[5] * arg(k).cos();
    }
    for k in &B {
        sb += ecc(k) * k[4] * arg(k).sin();
    }
    sl += 3958.0 * a1.sin() + 1962.0 * (lpr - f).sin() + 318.0 * a2.sin();
    sb += -2235.0 * lpr.sin()
        + 382.0 * a3.sin()
        + 175.0 * (a1 - f).sin()
        + 175.0 * (a1 + f).sin()
        + 127.0 * (lpr - mp).sin()
        - 115.0 * (lpr + mp).sin();
    let lon = lp + sl / 1e6 + dpsi;
    let (l, b) = (lon * D2R, sb / 1e6 * D2R);
    Body {
        ra: (l.sin() * eps.cos() - b.tan() * eps.sin()).atan2(l.cos()),
        dec: (b.sin() * eps.cos() + b.cos() * eps.sin() * l.sin()).asin(),
        km: 385000.56 + sr / 1000.0,
        lon: norm360(lon),
    }
}

/// (altitude, azimuth from true north) in degrees, seen from the Earth's centre.
fn horizontal(q: &Body, sidereal: f64, lat: f64) -> (f64, f64) {
    let h = sidereal * D2R - q.ra;
    let phi = lat * D2R;
    let s = phi.sin() * q.dec.sin() + phi.cos() * q.dec.cos() * h.cos();
    let az =
        (-q.dec.cos() * h.sin()).atan2(q.dec.sin() * phi.cos() - q.dec.cos() * phi.sin() * h.cos());
    (s.clamp(-1.0, 1.0).asin() * R2D, norm360(az * R2D))
}

/// Sun and moon at one moment and place; angles in degrees, without refraction.
#[derive(Clone, Copy, Debug)]
pub struct Sky {
    pub sun_alt: f64,
    pub moon_alt: f64,
    pub moon_az: f64,
    parallax: f64,
    moon_km: f64,
    elongation: f64,
    /// Lit part of the moon's disk, 0 to 1.
    pub lit: f64,
    pub waxing: bool,
}

impl Sky {
    pub fn at(ms: i64, lat: f64, lon: f64) -> Sky {
        let jd = ms as f64 / DAY as f64 + 2_440_587.5;
        let t = (jd + delta_t(jd) / 86400.0 - 2_451_545.0) / 36525.0;
        let nut = nutation(t);
        let (s, m) = (sun(t, nut), moon(t, nut));
        let d = jd - 2_451_545.0;
        let c = d / 36525.0;
        let gmst =
            280.46061837 + 360.98564736629 * d + 0.000387933 * c * c - c * c * c / 38710000.0;
        let sidereal = norm360(gmst + nut.0 * nut.1.cos()) + lon;
        let (sun_alt, _) = horizontal(&s, sidereal, lat);
        let (alt, moon_az) = horizontal(&m, sidereal, lat);
        let parallax = (6378.14 / m.km).asin() * R2D;
        let cos_psi = s.dec.sin() * m.dec.sin() + s.dec.cos() * m.dec.cos() * (s.ra - m.ra).cos();
        let psi = cos_psi.clamp(-1.0, 1.0).acos();
        let phase = (s.km * psi.sin()).atan2(m.km - s.km * psi.cos());
        Sky {
            sun_alt,
            moon_alt: alt - parallax * (alt * D2R).cos(),
            moon_az,
            parallax,
            moon_km: m.km,
            elongation: psi * R2D,
            lit: (1.0 + phase.cos()) / 2.0,
            waxing: norm360(m.lon - s.lon) < 180.0,
        }
    }

    /// The moon's upper edge above the flat horizon, with standard refraction; up when >= 0.
    fn moon_clear(&self) -> f64 {
        self.moon_alt + REFRACTION + 0.2725 * self.parallax
    }
}

/// Circular 171's atmospheric transmission for an altitude in degrees.
fn atmos(alt: f64) -> f64 {
    let u = (alt * D2R).sin();
    let x = 753.66156;
    let s = (x * (alt * D2R).cos() / (x + 1.0)).asin();
    let m = x * (s.cos() - u) + s.cos();
    ((-0.21 * m).exp() * u + 0.0289 * (-0.042 * m).exp() * (1.0 + (alt + 90.0) * u / 57.29577951))
        .max(0.0)
}

fn sun_lux(alt: f64) -> f64 {
    if alt < -18.0 {
        return 0.0;
    }
    133_775.0 * atmos(alt)
}

fn moon_lux(alt: f64, elongation: f64, km: f64) -> f64 {
    if alt < -18.0 || elongation <= 0.0 {
        return 0.0;
    }
    let e = elongation * D2R;
    let p = 0.892 * (-3.343 / (e / 2.0).tan().powf(0.632)).exp() + 0.0344 * (e.sin() - e * e.cos());
    let p = 0.418 * p / (1.0 - 0.005 * e.cos());
    (p * (MEAN_MOON_KM / km).powi(2) * atmos(alt)).max(0.0)
}

/// How a moment is judged to be high light level (HLL).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Standard {
    /// 2.2 millilux: USAF (AFI 11-214) and USN/USMC (MCO 3500.14).
    #[default]
    Lux,
    /// Army rule of thumb: moon at least 23 percent lit and 30 degrees up.
    Army,
}

impl Standard {
    pub const ALL: [Standard; 2] = [Standard::Lux, Standard::Army];
    pub fn label(self) -> &'static str {
        match self {
            Standard::Lux => "USAF, USN/USMC (2.2 millilux)",
            Standard::Army => "Army (23% moon, 30° up)",
        }
    }
    fn high(self, total: f64, sun: f64, s: &Sky) -> bool {
        match self {
            Standard::Lux => total >= 0.0022,
            Standard::Army => sun >= 0.0022 || (s.moon_alt >= 30.0 && s.lit >= 0.23),
        }
    }
}

/// Sky condition; the light is divided by Circular 171's factor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Cloud {
    #[default]
    Clear,
    Thin,
    Average,
    Dark,
}

impl Cloud {
    pub const ALL: [Cloud; 4] = [Cloud::Clear, Cloud::Thin, Cloud::Average, Cloud::Dark];
    pub fn label(self) -> &'static str {
        ["Clear", "Thin clouds", "Average clouds", "Dark stratus"][self as usize]
    }
    fn factor(self) -> f64 {
        [1.0, 2.0, 3.0, 10.0][self as usize]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    High,
    Mixed,
    Low,
    /// The sun never gets 12 degrees below the horizon.
    NoDark,
}

impl Level {
    pub fn label(self) -> &'static str {
        match self {
            Level::High => "High light (HLL)",
            Level::Mixed => "Mixed light",
            Level::Low => "Low light (LLL)",
            Level::NoDark => "No full darkness",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shadow {
    None,
    Long,
    Medium,
    Short,
}

/// A stretch of the dark window with the same kind of shadows.
#[derive(Clone, Copy, Debug)]
pub struct Shade {
    pub start: i64,
    pub end: i64,
    pub kind: Shadow,
    pub moon_az: f64,
    /// Moon low enough to glare in night vision goggles.
    pub glare: bool,
}

impl Shade {
    pub fn text(&self) -> String {
        let to = compass(self.moon_az + 180.0);
        let from = compass(self.moon_az);
        match self.kind {
            Shadow::Long if self.glare => {
                format!("Long shadows pointing {to}. Low moon: NVG glare looking {from}")
            }
            Shadow::Long => format!("Long shadows pointing {to}"),
            Shadow::Medium => format!("Medium shadows pointing {to}"),
            Shadow::Short => "Short shadows, moon high".into(),
            Shadow::None => "No moon shadows".into(),
        }
    }
}

pub fn compass(az: f64) -> &'static str {
    ["N", "NE", "E", "SE", "S", "SW", "W", "NW"][(norm360(az) / 45.0).round() as usize % 8]
}

#[derive(Clone, Copy, Debug)]
pub struct MoonEvent {
    pub time: i64,
    pub rise: bool,
    pub az: f64,
}

/// One night, noon to noon by the place's longitude. Times are UTC milliseconds.
#[derive(Clone, Debug)]
pub struct Night {
    pub start: i64,
    pub end: i64,
    pub sunset: Option<i64>,
    pub civil_dusk: Option<i64>,
    /// End of evening, and start of morning, nautical twilight.
    pub eent: Option<i64>,
    pub bmnt: Option<i64>,
    pub civil_dawn: Option<i64>,
    pub sunrise: Option<i64>,
    pub sun_never_sets: bool,
    pub sun_never_rises: bool,
    pub moon: Vec<MoonEvent>,
    /// With no moonrise or moonset: whether the moon is up all the time.
    pub moon_up: bool,
    pub lit_percent: f64,
    pub phase: &'static str,
    /// EENT to BMNT.
    pub window: Option<(i64, i64)>,
    pub level: Level,
    /// Part of the window that is HLL, 0 to 1.
    pub high_part: f64,
    /// When it is HLL, and whether only from twilight.
    pub high: Vec<(i64, i64, bool)>,
    /// Brightest moonlight in the window, lux.
    pub peak_moon_lux: f64,
    pub shadows: Vec<Shade>,
}

/// Hours from UTC by longitude alone (no daylight saving).
pub fn zone_hours(lon: f64) -> i64 {
    (lon / 15.0).round() as i64
}

/// The military letter of a zone from `zone_hours`.
pub fn zone_letter(hours: i64) -> char {
    match hours {
        1..=9 => (b'A' + hours as u8 - 1) as char,
        10..=12 => (b'K' + hours as u8 - 10) as char,
        -12..=-1 => (b'N' + (-hours) as u8 - 1) as char,
        _ => 'Z',
    }
}

/// The night a moment belongs to: its evening's date there, in days since 1970.
pub fn night_of(ms: i64, lon: f64) -> i64 {
    (ms + (zone_hours(lon) - 12) * HOUR).div_euclid(DAY)
}

/// Narrow a crossing between two times down to about a second.
fn bisect(mut lo: i64, mut hi: i64, rising: bool, f: impl Fn(i64) -> f64) -> i64 {
    for _ in 0..14 {
        let mid = (lo + hi).div_euclid(2);
        if rising == (f(mid) < 0.0) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    (lo + hi).div_euclid(2)
}

pub fn night(lat: f64, lon: f64, day: i64, standard: Standard, cloud: Cloud) -> Night {
    let start = day * DAY + (12 - zone_hours(lon)) * HOUR;
    let end = start + DAY;
    let times: Vec<i64> = (0..=DAY / STEP).map(|i| start + i * STEP).collect();
    let sky: Vec<Sky> = times.iter().map(|&t| Sky::at(t, lat, lon)).collect();

    let cross = |level: f64, rising: bool, from: i64| {
        (0..sky.len() - 1).find_map(|i| {
            let (a, b) = (sky[i].sun_alt - level, sky[i + 1].sun_alt - level);
            let hit = if rising {
                a < 0.0 && b >= 0.0
            } else {
                a >= 0.0 && b < 0.0
            };
            if !hit || times[i + 1] < from {
                return None;
            }
            let t = bisect(times[i], times[i + 1], rising, |t| {
                Sky::at(t, lat, lon).sun_alt - level
            });
            (t >= from).then_some(t)
        })
    };
    let pair = |level| {
        let down = cross(level, false, start);
        (down, cross(level, true, down.unwrap_or(start)))
    };
    let (sunset, sunrise) = pair(SUN_RISESET);
    let (civil_dusk, civil_dawn) = pair(CIVIL);
    let (eent, bmnt) = pair(NAUTICAL);

    let mut moon = Vec::new();
    for i in 0..sky.len() - 1 {
        let (a, b) = (sky[i].moon_clear(), sky[i + 1].moon_clear());
        if (a < 0.0) != (b < 0.0) {
            let rise = a < 0.0;
            let time = bisect(times[i], times[i + 1], rise, |t| {
                Sky::at(t, lat, lon).moon_clear()
            });
            moon.push(MoonEvent {
                time,
                rise,
                az: Sky::at(time, lat, lon).moon_az,
            });
        }
    }

    let dark = |s: &Sky| s.sun_alt < NAUTICAL;
    let window = sky
        .iter()
        .any(dark)
        .then(|| (eent.unwrap_or(start), bmnt.unwrap_or(end)))
        .filter(|(a, b)| b > a);
    let (from, to) = window.unwrap_or((start, end));
    let mid = Sky::at(from + (to - from) / 2, lat, lon);
    let mut n = Night {
        start,
        end,
        sunset,
        civil_dusk,
        eent,
        bmnt,
        civil_dawn,
        sunrise,
        sun_never_sets: sky.iter().all(|s| s.sun_alt >= SUN_RISESET),
        sun_never_rises: sky.iter().all(|s| s.sun_alt < SUN_RISESET),
        moon,
        moon_up: sky[0].moon_clear() >= 0.0,
        lit_percent: mid.lit * 100.0,
        phase: phase(mid.lit, mid.waxing),
        window,
        level: Level::NoDark,
        high_part: 0.0,
        high: Vec::new(),
        peak_moon_lux: 0.0,
        shadows: Vec::new(),
    };
    let Some((from, to)) = window else { return n };

    let (mut total, mut high) = (0, 0);
    let mut shades: Vec<Shade> = Vec::new();
    let mut t = from;
    while t < to {
        let s = Sky::at(t, lat, lon);
        let next = (t + STEP).min(to);
        let sun = sun_lux(s.sun_alt) / cloud.factor();
        let moon = moon_lux(s.moon_alt, s.elongation, s.moon_km) / cloud.factor();
        n.peak_moon_lux = n.peak_moon_lux.max(moon);
        total += 1;
        if standard.high(sun + moon, sun, &s) {
            high += 1;
            let twilight = !standard.high(moon, 0.0, &s);
            match n.high.last_mut() {
                Some(p) if p.1 == t => *p = (p.0, next, p.2 && twilight),
                _ => n.high.push((t, next, twilight)),
            }
        }
        let kind = match s.moon_alt {
            a if a <= 0.0 || moon < CAST_MIN_LUX => Shadow::None,
            a if a < 20.0 => Shadow::Long,
            a if a < 45.0 => Shadow::Medium,
            _ => Shadow::Short,
        };
        let glare = kind == Shadow::Long && s.moon_alt < 15.0;
        match shades.last_mut() {
            Some(p) if p.kind == kind => {
                p.end = next;
                p.glare |= glare;
            }
            _ => shades.push(Shade {
                start: t,
                end: next,
                kind,
                moon_az: 0.0,
                glare,
            }),
        }
        t = next;
    }
    n.high_part = high as f64 / total as f64;
    n.level = match n.high_part {
        p if p >= 0.9 => Level::High,
        p if p <= 0.1 => Level::Low,
        _ => Level::Mixed,
    };
    // fold pieces under 15 minutes into their neighbour
    for s in shades {
        match n.shadows.last_mut() {
            Some(p) if s.end - s.start < 15 * 60_000 || p.kind == s.kind => {
                p.end = s.end;
                p.glare |= p.kind == s.kind && s.glare;
            }
            _ => n.shadows.push(s),
        }
    }
    if n.shadows.len() > 1 && n.shadows[0].end - n.shadows[0].start < 15 * 60_000 {
        let first = n.shadows.remove(0);
        n.shadows[0].start = first.start;
    }
    for s in &mut n.shadows {
        s.moon_az = Sky::at((s.start + s.end) / 2, lat, lon).moon_az;
    }
    n
}

fn phase(lit: f64, waxing: bool) -> &'static str {
    match (lit, waxing) {
        (l, _) if l < 0.02 => "New",
        (l, _) if l > 0.98 => "Full",
        (l, true) if (0.45..=0.55).contains(&l) => "First Quarter",
        (l, false) if (0.45..=0.55).contains(&l) => "Last Quarter",
        (l, true) if l < 0.5 => "Waxing Crescent",
        (l, false) if l < 0.5 => "Waning Crescent",
        (_, true) => "Waxing Gibbous",
        (_, false) => "Waning Gibbous",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const DC: (f64, f64) = (38.89, -77.04);

    fn dc(day: i64) -> Night {
        night(DC.0, DC.1, day, Standard::Lux, Cloud::Clear)
    }

    /// Illum-TAK's table from NASA JPL's DE421: 300 nights at 10 sites, 55 S to 70 N, 2026-2036.
    #[test]
    fn agrees_with_jpl_de421() {
        let table = include_str!("../tests/jpl_de421_reference.csv");
        let mut nights = std::collections::BTreeMap::<_, Vec<Vec<&str>>>::new();
        for l in table
            .lines()
            .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        {
            let p: Vec<&str> = l.split(',').collect();
            nights.entry((p[0], p[3])).or_default().push(p);
        }
        assert_eq!(nights.len(), 300);
        for ((name, day), rows) in nights {
            let (lat, lon) = (rows[0][1].parse().unwrap(), rows[0][2].parse().unwrap());
            let n = night(lat, lon, day.parse().unwrap(), Standard::Lux, Cloud::Clear);
            let grazing = matches!((n.eent, n.bmnt), (Some(a), Some(b)) if b - a < 3 * HOUR);
            let sun_tol = if grazing { 180_000 } else { 60_000 };
            let (mut rises, mut sets) = (vec![], vec![]);
            for p in &rows {
                let want: Option<i64> = p[5].parse().ok();
                let got = match p[4] {
                    "sunset" => n.sunset,
                    "eent" => n.eent,
                    "bmnt" => n.bmnt,
                    "sunrise" => n.sunrise,
                    "moonrise" => {
                        rises.extend(want);
                        continue;
                    }
                    "moonset" => {
                        sets.extend(want);
                        continue;
                    }
                    "illum" => {
                        let lit = Sky::at(want.unwrap(), lat, lon).lit;
                        assert!(
                            (lit - p[6].parse::<f64>().unwrap()).abs() < 0.005,
                            "{name} {day}"
                        );
                        continue;
                    }
                    k => panic!("{k}"),
                };
                match (want, got) {
                    (Some(a), Some(b)) => {
                        assert!((a - b).abs() <= sun_tol, "{name} {day} {} {}", p[4], a - b)
                    }
                    _ => assert_eq!(want, got, "{name} {day} {}", p[4]),
                }
            }
            let tol = 120_000;
            let edge = |t: i64| (t - n.start).abs() < tol || (t - n.end).abs() < tol;
            for (rise, want) in [(true, rises), (false, sets)] {
                let got: Vec<i64> = n
                    .moon
                    .iter()
                    .filter(|e| e.rise == rise)
                    .map(|e| e.time)
                    .collect();
                let near = |t: i64, v: &[i64]| v.iter().any(|x| (x - t).abs() <= tol);
                assert!(
                    want.iter().all(|&t| near(t, &got) || edge(t)),
                    "{name} {day} moon"
                );
                assert!(
                    got.iter().all(|&t| near(t, &want) || edge(t)),
                    "{name} {day} extra"
                );
            }
        }
    }

    #[test]
    fn light_matches_published_figures() {
        let elong = (1.0f64 - 2.0 * 0.20).acos() * R2D;
        assert!((moon_lux(30.0, elong, MEAN_MOON_KM) - 0.0022).abs() < 0.0003);
        assert!((0.25..0.45).contains(&moon_lux(90.0, 180.0, MEAN_MOON_KM)));
        assert!((0.001..0.01).contains(&sun_lux(-12.0)));
        assert!(sun_lux(90.0) > 9e4);
        assert_eq!(moon_lux(-30.0, 120.0, MEAN_MOON_KM), 0.0);
    }

    #[test]
    fn levels() {
        // 2026-11-24 full moon, 2026-11-09 new moon, 2026-10-29 late moonrise
        let (full, new, late) = (dc(20781), dc(20766), dc(20755));
        assert!(full.lit_percent > 95.0 && full.level == Level::High);
        assert!(new.lit_percent < 5.0 && new.level == Level::Low);
        assert_eq!(late.level, Level::Mixed);
        assert!(
            late.high[0].2 && !late.high.last().unwrap().2,
            "twilight first, then the moon"
        );
        assert_eq!(late.high[0].0, late.eent.unwrap());
        for n in [&full, &new, &late] {
            let (a, b) = n.window.unwrap();
            assert_eq!((n.shadows[0].start, n.shadows.last().unwrap().end), (a, b));
            assert!(n
                .shadows
                .windows(2)
                .all(|w| w[0].end == w[1].start && w[0].kind != w[1].kind));
        }
        let cloudy = night(DC.0, DC.1, 20781, Standard::Lux, Cloud::Dark);
        assert!(cloudy.peak_moon_lux < 0.05);
    }

    #[test]
    fn far_north() {
        // Tromso: midnight sun on 2027-06-21; no sunset but dark on 2026-12-21
        let june = night(69.65, 18.96, 20990, Standard::Army, Cloud::Clear);
        assert!(june.sun_never_sets && june.window.is_none() && june.level == Level::NoDark);
        let dec = night(69.65, 18.96, 20808, Standard::Army, Cloud::Clear);
        assert!(dec.sun_never_rises && dec.sunset.is_none() && dec.window.is_some());
    }

    #[test]
    fn zones_and_nights() {
        assert_eq!(zone_letter(zone_hours(DC.1)), 'R');
        assert_eq!(
            (zone_letter(0), zone_letter(9), zone_letter(10)),
            ('Z', 'I', 'K')
        );
        assert_eq!((zone_letter(12), zone_letter(-12)), ('M', 'Y'));
        // 03:00Z is still the evening before in Washington
        assert_eq!(night_of(20781 * DAY + 3 * HOUR, DC.1), 20780);
        for lon in [-180.0, 180.0] {
            for lat in [-90.0, 90.0] {
                night(lat, lon, 20781, Standard::Army, Cloud::Thin);
            }
        }
    }
}
