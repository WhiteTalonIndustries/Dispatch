// SPDX-License-Identifier: GPL-3.0-or-later
//! Locations as written in reports: Maidenhead locators, MGRS and "lat,lon", with how precise
//! each one is. No network, no libraries.
//!
//! Ported from JS8-Tactical (`Geo.kt`, `Cot.kt`; S2 Underground, GPL-3.0).

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LatLon {
    pub lat: f64,
    pub lon: f64,
}

/// A location and its circular error in metres: half the diagonal of the grid cell it names.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub at: LatLon,
    pub ce_m: f64,
}

/// "±7 m", "±108 km".
pub fn precision_text(ce_m: f64) -> String {
    if ce_m >= 1000.0 {
        format!("±{:.0} km", ce_m / 1000.0)
    } else {
        format!("±{ce_m:.0} m")
    }
}

/// Centre of a 4-, 6- or 8-character Maidenhead locator. (Two letters are not taken as a
/// location: "L:NC" or "L:HQ" would land in the wrong part of the world.)
pub fn maidenhead(s: &str) -> Option<Place> {
    let g = s.trim().to_ascii_uppercase();
    let b = g.as_bytes();
    if !matches!(b.len(), 4 | 6 | 8) {
        return None;
    }
    let ok = b.iter().enumerate().all(|(i, c)| match i {
        0 | 1 => (b'A'..=b'R').contains(c),
        4 | 5 => (b'A'..=b'X').contains(c),
        _ => c.is_ascii_digit(),
    });
    if !ok {
        return None;
    }
    let (mut lon, mut lat) = (-180.0, -90.0);
    let (mut w, mut h) = (20.0, 10.0);
    for (i, p) in b.chunks(2).enumerate() {
        let (base, div) = match i {
            0 => (b'A', 1.0),
            2 => (b'A', 24.0),
            _ => (b'0', 10.0),
        };
        w /= div;
        h /= div;
        lon += (p[0] - base) as f64 * w;
        lat += (p[1] - base) as f64 * h;
    }
    let at = LatLon {
        lat: lat + h / 2.0,
        lon: lon + w / 2.0,
    };
    let (dy, dx) = (h * 111_320.0, w * 111_320.0 * at.lat.to_radians().cos());
    Some(Place {
        at,
        ce_m: 0.5 * dy.hypot(dx),
    })
}

/// The 4- or 6-character locator of a point.
pub fn to_maidenhead(p: LatLon, chars: usize) -> String {
    // sixths of a thousandth of a field would do; clamp so 180 E and 90 N stay on the grid
    let mut x = ((p.lon + 180.0) / 20.0).clamp(0.0, 17.999_999);
    let mut y = ((p.lat + 90.0) / 10.0).clamp(0.0, 17.999_999);
    let mut s = String::new();
    for (base, next) in [(b'A', 10.0), (b'0', 24.0), (b'A', 10.0)] {
        if s.len() >= chars {
            break;
        }
        s.push((base + x as u8) as char);
        s.push((base + y as u8) as char);
        x = x.fract() * next;
        y = y.fract() * next;
    }
    s
}

/// Great-circle distance in km and initial bearing in degrees from `a` to `b`.
pub fn distance_bearing(a: LatLon, b: LatLon) -> (f64, f64) {
    let (p1, p2) = (a.lat.to_radians(), b.lat.to_radians());
    let dl = (b.lon - a.lon).to_radians();
    let h = ((p2 - p1) / 2.0).sin().powi(2) + p1.cos() * p2.cos() * (dl / 2.0).sin().powi(2);
    let km = 2.0 * 6371.0 * h.clamp(0.0, 1.0).sqrt().asin();
    let y = dl.sin() * p2.cos();
    let x = p1.cos() * p2.sin() - p1.sin() * p2.cos() * dl.cos();
    (km, y.atan2(x).to_degrees().rem_euclid(360.0))
}

// WGS84 and UTM
const A: f64 = 6_378_137.0;
const F: f64 = 1.0 / 298.257_223_563;
const K0: f64 = 0.9996;
const E2: f64 = F * (2.0 - F);
const EP2: f64 = E2 / (1.0 - E2);
const E4: f64 = E2 * E2;
const E6: f64 = E4 * E2;

/// UTM northing on a zone's central meridian (metres from the equator, negative south of it).
fn meridian_northing(lat: f64) -> f64 {
    let p = lat.to_radians();
    K0 * A
        * ((1.0 - E2 / 4.0 - 3.0 * E4 / 64.0 - 5.0 * E6 / 256.0) * p
            - (3.0 * E2 / 8.0 + 3.0 * E4 / 32.0 + 45.0 * E6 / 1024.0) * (2.0 * p).sin()
            + (15.0 * E4 / 256.0 + 45.0 * E6 / 1024.0) * (4.0 * p).sin()
            - (35.0 * E6 / 3072.0) * (6.0 * p).sin())
}

/// Latitude and degrees east of the central meridian, from easting and signed northing.
fn from_utm(easting: f64, northing: f64) -> (f64, f64) {
    let x = easting - 500_000.0;
    let mu = northing / K0 / (A * (1.0 - E2 / 4.0 - 3.0 * E4 / 64.0 - 5.0 * E6 / 256.0));
    let s = (1.0 - E2).sqrt();
    let e1 = (1.0 - s) / (1.0 + s);
    let p1 = mu
        + (3.0 * e1 / 2.0 - 27.0 * e1.powi(3) / 32.0) * (2.0 * mu).sin()
        + (21.0 * e1 * e1 / 16.0 - 55.0 * e1.powi(4) / 32.0) * (4.0 * mu).sin()
        + (151.0 * e1.powi(3) / 96.0) * (6.0 * mu).sin()
        + (1097.0 * e1.powi(4) / 512.0) * (8.0 * mu).sin();
    let w = 1.0 - E2 * p1.sin().powi(2);
    let n1 = A / w.sqrt();
    let t1 = p1.tan().powi(2);
    let c1 = EP2 * p1.cos().powi(2);
    let r1 = A * (1.0 - E2) / w.powf(1.5);
    let d = x / (n1 * K0);
    let lat = p1
        - (n1 * p1.tan() / r1)
            * (d * d / 2.0
                - (5.0 + 3.0 * t1 + 10.0 * c1 - 4.0 * c1 * c1 - 9.0 * EP2) * d.powi(4) / 24.0
                + (61.0 + 90.0 * t1 + 298.0 * c1 + 45.0 * t1 * t1 - 252.0 * EP2 - 3.0 * c1 * c1)
                    * d.powi(6)
                    / 720.0);
    let lon = (d - (1.0 + 2.0 * t1 + c1) * d.powi(3) / 6.0
        + (5.0 - 2.0 * c1 + 28.0 * t1 - 3.0 * c1 * c1 + 8.0 * EP2 + 24.0 * t1 * t1) * d.powi(5)
            / 120.0)
        / p1.cos();
    (lat.to_degrees(), lon.to_degrees())
}

const BANDS: &str = "CDEFGHJKLMNPQRSTUVWX";
const COLS: [&str; 3] = ["ABCDEFGH", "JKLMNPQR", "STUVWXYZ"];
const ROWS: &str = "ABCDEFGHJKLMNPQRSTUV";

/// Centre of an MGRS square ("18S UJ 2348 0648", spaces optional).
pub fn mgrs(s: &str) -> Option<Place> {
    let t = s.trim().to_ascii_uppercase();
    let nz = t.bytes().take_while(u8::is_ascii_digit).count();
    if !(1..=2).contains(&nz) {
        return None;
    }
    let zone: i32 = t[..nz].parse().ok().filter(|z| (1..=60).contains(z))?;
    // band, column and row letters, then the digits
    let mut letters = Vec::new();
    let mut rest = &t[nz..];
    while letters.len() < 3 {
        rest = rest.trim_start();
        let c = rest.chars().next().filter(char::is_ascii_uppercase)?;
        letters.push(c);
        rest = &rest[1..];
    }
    let groups: Vec<&str> = rest.split_whitespace().collect();
    let digits = groups.concat();
    let half = digits.len() / 2;
    if !digits.bytes().all(|c| c.is_ascii_digit())
        || digits.len() % 2 != 0
        || half > 5
        || groups.len() > 2
        || (groups.len() == 2 && groups[0].len() != groups[1].len())
    {
        return None;
    }
    let cell = 10f64.powi(5 - half as i32);
    let axis = |d: &str| d.parse::<f64>().unwrap_or(0.0) * cell + cell / 2.0;
    let band = BANDS.find(letters[0])?;
    let col = COLS[(zone as usize - 1) % 3].find(letters[1])?;
    let shift = if zone % 2 == 0 { 5 } else { 0 };
    let row = (ROWS.find(letters[2])? as i32 - shift).rem_euclid(20);
    let easting = (col + 1) as f64 * 100_000.0 + axis(&digits[..half]);

    // row letters repeat every 2,000 km: take the one that lands in the latitude band
    let south = -80.0 + band as f64 * 8.0;
    let north = if letters[0] == 'X' { 84.0 } else { south + 8.0 };
    let false_n = if south < 0.0 { 10_000_000.0 } else { 0.0 };
    let min_n = meridian_northing(south) + false_n - 100_000.0;
    let mut northing = row as f64 * 100_000.0 + axis(&digits[half..]);
    while northing < min_n {
        northing += 2_000_000.0;
    }
    let (lat, east) = from_utm(easting, northing - false_n);
    // letters that name no square in this zone and band (zones reach 6 degrees from their
    // central meridian in Norway and Svalbard)
    if !lat.is_finite()
        || !east.is_finite()
        || east.abs() > 6.5
        || !(south - 0.5..=north + 0.5).contains(&lat)
    {
        return None;
    }
    let lon = ((zone - 1) as f64 * 6.0 - 177.0 + east + 180.0).rem_euclid(360.0) - 180.0;
    Some(Place {
        at: LatLon { lat, lon },
        ce_m: cell * std::f64::consts::FRAC_1_SQRT_2,
    })
}

/// Decimal degrees: "32.7767,-96.7970" (comma or space).
fn lat_lon(s: &str) -> Option<Place> {
    let mut it = s
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|p| !p.is_empty());
    let (a, b) = (it.next()?, it.next()?);
    let plain = |p: &str| {
        p.strip_prefix('-').unwrap_or(p).split('.').count() <= 2
            && p.bytes()
                .enumerate()
                .all(|(i, c)| c.is_ascii_digit() || c == b'.' || (i == 0 && c == b'-'))
    };
    if it.next().is_some() || !plain(a) || !plain(b) {
        return None;
    }
    let (lat, lon): (f64, f64) = (a.parse().ok()?, b.parse().ok()?);
    if lat.abs() > 90.0 || lon.abs() > 180.0 {
        return None;
    }
    let decimals = |p: &str| p.split_once('.').map_or(0, |(_, d)| d.len());
    let ce_m = match decimals(a).min(decimals(b)) {
        0 => 80_000.0,
        1 => 8_000.0,
        2 => 800.0,
        3 => 80.0,
        _ => 10.0,
    };
    Some(Place {
        at: LatLon { lat, lon },
        ce_m,
    })
}

/// MGRS, a Maidenhead locator, or "lat,lon".
pub fn parse_location(s: &str) -> Option<Place> {
    mgrs(s).or_else(|| maidenhead(s)).or_else(|| lat_lon(s))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(p: Option<Place>, lat: f64, lon: f64, tol_m: f64) {
        let p = p.expect("a location").at;
        let dy = (p.lat - lat) * 111_320.0;
        let dx = (p.lon - lon) * 111_320.0 * lat.to_radians().cos();
        assert!(dy.hypot(dx) < tol_m, "{p:?} is {} m off", dy.hypot(dx));
    }

    #[test]
    fn mgrs_matches_geotrans() {
        // reference values from NGA GeoTrans, as in JS8-Tactical's tests
        near(mgrs("18S UJ 23478 06483"), 38.8895, -77.0353, 10.0);
        near(mgrs("18SUJ2347806483"), 38.8895, -77.0353, 10.0);
        near(mgrs("56H LH 34900 52288"), -33.8568, 151.2153, 10.0);
        near(mgrs("32V KN 97230 00510"), 60.39, 5.32, 10.0);
        near(mgrs("27W VM 54138 13689"), 64.1466, -21.9426, 10.0);
        near(mgrs("18s uj 2347 0648"), 38.8895, -77.0353, 20.0);
    }

    #[test]
    fn not_mgrs() {
        for s in [
            "3XSU",
            "18S UJ 123 45",
            "18SUJ123",
            "61SUJ",
            "18S",
            "",
            "18S UJ 1é",
            "1XAU00",
        ] {
            assert_eq!(mgrs(s), None, "{s}");
        }
        // west of the date line wraps to the east
        let p = mgrs("1RAP").unwrap().at;
        assert!(p.lon > 170.0 && p.lon <= 180.0, "{p:?}");
    }

    #[test]
    fn maidenhead_squares() {
        near(maidenhead("FN31pr"), 41.729, -72.708, 500.0);
        near(maidenhead("FM16"), 36.5, -77.0, 1.0);
        for s in ["ZZ99", "HQ", "FM1", "FM16D", "FM16ZZ", "FM16é"] {
            assert_eq!(maidenhead(s), None, "{s}");
        }
    }

    #[test]
    fn locators_distances_and_bearings() {
        let hartford = LatLon {
            lat: 41.729,
            lon: -72.708,
        };
        assert_eq!(to_maidenhead(hartford, 6), "FN31PR");
        assert_eq!(to_maidenhead(hartford, 4), "FN31");
        for g in ["AA00AA", "RR99XX", "FM16DV"] {
            assert_eq!(to_maidenhead(maidenhead(g).unwrap().at, 6), g);
        }
        let ll = |lat, lon| LatLon { lat, lon };
        let (km, deg) = distance_bearing(ll(0.0, 179.0), ll(0.0, -179.0));
        assert!((km - 222.4).abs() < 0.1 && (deg - 90.0).abs() < 1e-6);
        // New York to London: 5,570 km, starting out north-east
        let (km, deg) = distance_bearing(ll(40.7128, -74.006), ll(51.5074, -0.1278));
        assert!(
            (km - 5570.0).abs() < 5.0 && (deg - 51.2).abs() < 0.2,
            "{km} {deg}"
        );
    }

    #[test]
    fn precision_follows_what_was_sent() {
        let ce = |s: &str| parse_location(s).unwrap().ce_m;
        assert!((ce("18SUJ") - 70_710.0).abs() < 1.0);
        assert!((ce("18S UJ 1234 5678") - 7.071).abs() < 0.01);
        assert!((100_000.0..120_000.0).contains(&ce("EM12")));
        assert!((2_500.0..5_000.0).contains(&ce("EM12KX")));
        assert_eq!(ce("32.7767,-96.7970"), 10.0);
        assert_eq!(precision_text(ce("18SUJ12345678")), "±7 m");
    }

    #[test]
    fn other_forms() {
        near(parse_location("35.1, -80.2"), 35.1, -80.2, 1.0);
        for s in ["ROAD BLOCKED", "91,0", "NAN,NAN", "1,2,3", ""] {
            assert_eq!(parse_location(s), None, "{s}");
        }
    }
}
