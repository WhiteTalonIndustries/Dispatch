// SPDX-License-Identifier: GPL-3.0-or-later
//! Markers from TAK devices (ATAK, WinTAK, ...) for Dispatch's own map: Cursor on Target events
//! received over UDP, as XML or as TAK's protocol version 1 (protobuf). Off unless the operator
//! turns it on. What is received is only shown: it is never transmitted, sent on or saved.
//!
//! Anyone on the network can send these events, so nothing in them is trusted: sizes and counts
//! are limited, and marks say where they came from. Shapes (such as the zones around a hazard)
//! are drawn as the sender drew them; Dispatch doesn't work out or check them.

use crate::geo::{LatLon, Place};
use crate::session::{utc, utc_text};
use crate::tak::{Mark, MarkKind};
use std::collections::HashMap;
use std::net::{Ipv4Addr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// ATAK's "mesh SA" multicast group and port.
const GROUP: Ipv4Addr = Ipv4Addr::new(239, 2, 3, 1);
const PORT: u16 = 6969;
/// Most markers and shapes kept.
const KEEP: usize = 2000;
/// Most events waiting for the interface to take them.
const QUEUE: usize = 4000;
const MAX_ELEMENTS: usize = 10_000;
const MAX_POINTS: usize = 5000;
/// Largest circle drawn, metres.
const MAX_RADIUS: f64 = 5_000_000.0;
/// After an error, try again this much later.
const RETRY: Duration = Duration::from_secs(30);
/// With nothing heard for this long, join the group again: the network may have changed.
const QUIET: Duration = Duration::from_secs(120);

// ------------------------------------------------------------------------------------------------
// XML: just enough for CoT events. No DTDs, so no entities but the standard ones.

#[derive(Debug, Default)]
pub(crate) struct Element {
    pub(crate) name: String,
    attrs: Vec<(String, String)>,
    pub(crate) text: String,
    /// The element this one is in, by its place in the document; its own place for the first.
    pub(crate) parent: usize,
}

impl Element {
    fn get(&self, k: &str) -> Option<&str> {
        let a = self.attrs.iter().find(|a| a.0 == k)?;
        Some(a.1.trim()).filter(|v| !v.is_empty())
    }
    fn num(&self, k: &str) -> Option<f64> {
        self.get(k)?.parse().ok().filter(|x: &f64| x.is_finite())
    }
}

fn unescape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        o += &rest[..i];
        rest = &rest[i..];
        let end = rest.bytes().take(12).position(|b| b == b';');
        let c = end.and_then(|e| match &rest[1..e] {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            n => {
                let n = n.strip_prefix('#')?;
                let code = match n.strip_prefix(['x', 'X']) {
                    Some(h) => u32::from_str_radix(h, 16),
                    None => n.parse(),
                };
                char::from_u32(code.ok()?)
            }
        });
        match (c, end) {
            (Some(c), Some(e)) => {
                o.push(c);
                rest = &rest[e + 1..];
            }
            _ => {
                o.push('&');
                rest = &rest[1..];
            }
        }
    }
    o + rest
}

/// `a="1" b='2'`
fn attributes(mut s: &str) -> Option<Vec<(String, String)>> {
    let mut v = Vec::new();
    loop {
        s = s.trim_start();
        if s.is_empty() {
            return Some(v);
        }
        let (name, rest) = s.split_once('=')?;
        let rest = rest.trim_start();
        let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let (value, rest) = rest[1..].split_once(quote)?;
        v.push((name.trim().to_string(), unescape(value)));
        s = rest;
    }
}

/// Every element in document order. None if it is not well formed or has more than `most`.
pub(crate) fn elements(xml: &str, most: usize) -> Option<Vec<Element>> {
    let mut all: Vec<Element> = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    let mut s = xml;
    loop {
        let i = s.find('<').unwrap_or(s.len());
        if let Some(&o) = open.last() {
            all[o].text += &unescape(&s[..i]);
        }
        s = &s[i..];
        if s.is_empty() {
            return open.is_empty().then_some(all);
        }
        if let Some(r) = s.strip_prefix("<!--") {
            s = r.split_once("-->")?.1;
        } else if let Some(r) = s.strip_prefix("<![CDATA[") {
            let (text, r) = r.split_once("]]>")?;
            all[*open.last()?].text += text;
            s = r;
        } else if let Some(r) = s.strip_prefix("<?") {
            s = r.split_once("?>")?.1;
        } else if s.starts_with("<!") {
            return None;
        } else if let Some(r) = s.strip_prefix("</") {
            let (name, r) = r.split_once('>')?;
            if all[open.pop()?].name != name.trim() {
                return None;
            }
            s = r;
        } else {
            // the end of the tag: a '>' outside quotes
            let mut quote = None;
            let end = s.bytes().position(|b| {
                match quote {
                    Some(q) if b == q => quote = None,
                    None if b == b'"' || b == b'\'' => quote = Some(b),
                    None if b == b'>' => return true,
                    _ => {}
                }
                false
            })?;
            let tag = &s[1..end];
            s = &s[end + 1..];
            let (tag, empty) = match tag.strip_suffix('/') {
                Some(t) => (t, true),
                None => (tag, false),
            };
            let (name, rest) = tag.split_once(char::is_whitespace).unwrap_or((tag, ""));
            if name.is_empty() || all.len() >= most {
                return None;
            }
            all.push(Element {
                name: name.to_string(),
                attrs: attributes(rest)?,
                text: String::new(),
                parent: open.last().copied().unwrap_or(all.len()),
            });
            if !empty {
                open.push(all.len() - 1);
            }
        }
    }
}

// ------------------------------------------------------------------------------------------------
// Protobuf: just enough for TAK's messages (takmessage.proto, cotevent.proto, detail.proto).

enum Value<'a> {
    Int(u64),
    Double(f64),
    Bytes(&'a [u8]),
}

fn varint(d: &mut &[u8]) -> Option<u64> {
    let mut x = 0;
    for shift in (0..64).step_by(7) {
        let (&b, rest) = d.split_first()?;
        *d = rest;
        x |= u64::from(b & 0x7f) << shift;
        if b < 0x80 {
            return Some(x);
        }
    }
    None
}

fn fields(mut d: &[u8]) -> Option<Vec<(u64, Value<'_>)>> {
    let mut v = Vec::new();
    while !d.is_empty() {
        let key = varint(&mut d)?;
        let value = match key & 7 {
            0 => Value::Int(varint(&mut d)?),
            1 => {
                let (b, rest) = d.split_first_chunk::<8>()?;
                d = rest;
                Value::Double(f64::from_le_bytes(*b))
            }
            2 => {
                let n = usize::try_from(varint(&mut d)?).ok()?;
                let (b, rest) = d.split_at_checked(n)?;
                d = rest;
                Value::Bytes(b)
            }
            5 => {
                d = d.get(4..)?;
                continue;
            }
            _ => return None,
        };
        v.push((key >> 3, value));
    }
    Some(v)
}

/// A message whose fields are all text, as an element with those as attributes.
fn text_element(name: &str, d: &[u8], keys: &[&str]) -> Option<Element> {
    let mut e = Element {
        name: name.into(),
        ..Element::default()
    };
    for (k, v) in fields(d)? {
        let i = (k as usize).wrapping_sub(1);
        if let (Some(key), Value::Bytes(b)) = (keys.get(i), v) {
            e.attrs
                .push((key.to_string(), String::from_utf8_lossy(b).into_owned()));
        }
    }
    Some(e)
}

// ------------------------------------------------------------------------------------------------

/// An event as sent, before we make sense of it.
#[derive(Default)]
struct Raw {
    uid: String,
    kind: String,
    /// How long it is good for, in seconds, by the sender's clock.
    life: Option<f64>,
    lat: f64,
    lon: f64,
    ce: f64,
    detail: Vec<Element>,
}

/// "2026-11-01T14:53:05.000Z" to Unix time.
fn time(s: &str) -> Option<f64> {
    let (d, h) = s.trim().strip_suffix('Z')?.split_once('T')?;
    let nums =
        |s: &str, sep| -> Option<Vec<f64>> { s.split(sep).map(|x| x.parse().ok()).collect() };
    let (d, h) = (nums(d, '-')?, nums(h, ':')?);
    let ([y, m, day], [hh, mm, ss]) = (&d[..], &h[..]) else {
        return None;
    };
    if !(1900.0..10_000.0).contains(y) || !(1.0..=12.0).contains(m) || !(1.0..=31.0).contains(day) {
        return None;
    }
    // days-from-civil (H. Hinnant)
    let (m, day) = (*m as i64, *day as i64);
    let y = *y as i64 - i64::from(m <= 2);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let days = y.div_euclid(400) * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    Some(days as f64 * 86_400.0 + hh * 3600.0 + mm * 60.0 + ss)
}

fn from_xml(s: &str) -> Option<Raw> {
    let mut all = elements(s, MAX_ELEMENTS)?;
    if all.first()?.name != "event" {
        return None;
    }
    let detail = all.split_off(1);
    let ev = &all[0];
    let p = detail.iter().find(|e| e.name == "point")?;
    let t = |k| ev.get(k).and_then(time);
    Some(Raw {
        uid: ev.get("uid")?.into(),
        kind: ev.get("type")?.into(),
        life: t("stale").zip(t("time")).map(|(a, b)| a - b),
        lat: p.num("lat")?,
        lon: p.num("lon")?,
        ce: p.num("ce").unwrap_or(f64::MAX),
        detail,
    })
}

/// A TakMessage.
fn from_proto(d: &[u8]) -> Option<Raw> {
    let event = fields(d)?.into_iter().find_map(|(k, v)| match v {
        Value::Bytes(b) if k == 2 => Some(b),
        _ => None,
    })?;
    let mut r = Raw::default();
    let (mut sent, mut stale) = (0, 0);
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    for (k, v) in fields(event)? {
        match (k, v) {
            (1, Value::Bytes(b)) => r.kind = text(b),
            (5, Value::Bytes(b)) => r.uid = text(b),
            (6, Value::Int(t)) => sent = t,
            (8, Value::Int(t)) => stale = t,
            (10, Value::Double(x)) => r.lat = x,
            (11, Value::Double(x)) => r.lon = x,
            (13, Value::Double(x)) => r.ce = x,
            (15, Value::Bytes(b)) => {
                for (k, v) in fields(b)? {
                    match (k, v) {
                        // the rest of the detail, which didn't fit a message of its own
                        (1, Value::Bytes(b)) => {
                            r.detail.extend(elements(std::str::from_utf8(b).ok()?, MAX_ELEMENTS)?)
                        }
                        (2, Value::Bytes(b)) => {
                            r.detail
                                .push(text_element("contact", b, &["endpoint", "callsign"])?)
                        }
                        (3, Value::Bytes(b)) => {
                            r.detail
                                .push(text_element("__group", b, &["name", "role"])?)
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    if sent > 0 && stale > 0 {
        r.life = Some((stale as f64 - sent as f64) / 1000.0);
    }
    (!r.uid.is_empty() && !r.kind.is_empty()).then_some(r)
}

/// Text from outside, safe to show: no control or direction-changing characters, and not too
/// long. A cut is marked: what is left out may be a warning.
fn clean(s: &str, most: usize) -> String {
    let shown = |c: &char| {
        (*c == '\n' || !c.is_control())
            && !matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    let mut o: String = s.trim().chars().filter(shown).take(most + 1).collect();
    if o.chars().count() > most {
        o.pop();
        o.push('…');
    }
    o
}

/// What an event asks us to do.
#[derive(Debug)]
enum Action {
    Show(Box<Item>),
    Remove(String),
}

#[derive(Debug)]
struct Item {
    mark: Mark,
    /// The marker this shape belongs to; it goes when the marker does.
    parent: Option<String>,
    expires: f64,
}

/// Is it something with a place on a map? (Chat, pings, tasking and so on are not.)
fn mapped(kind: &str) -> bool {
    ["a-", "b-m-", "b-r-", "b-a-", "b-i-", "u-"]
        .iter()
        .any(|p| kind.starts_with(p))
}

/// A CoT type in words.
fn kind_text(kind: &str) -> String {
    let mut w = kind.split('-');
    match w.next() {
        Some("a") => {
            let who = match w.next().unwrap_or("") {
                "f" | "a" => "Friendly",
                "h" | "s" | "j" | "k" => "Hostile or hazard",
                "n" => "Neutral",
                _ => "Unknown",
            };
            let at = match w.next().unwrap_or("") {
                "A" => ", air",
                "S" => ", sea",
                "U" => ", underwater",
                "P" => ", space",
                "G" | "F" => ", ground",
                _ => "",
            };
            format!("{who}{at}")
        }
        Some("u") => "Drawing".into(),
        _ if kind.starts_with("b-m-r") => "Route".into(),
        _ if kind.starts_with("b-r") => "Casualty report".into(),
        _ if kind.starts_with("b-a") => "EMERGENCY alert".into(),
        _ => "Point".into(),
    }
}

/// ATAK's team colours.
fn team(name: &str) -> Option<[u8; 3]> {
    Some(match name.to_ascii_lowercase().as_str() {
        "white" => [255, 255, 255],
        "yellow" => [255, 255, 0],
        "orange" => [255, 119, 0],
        "magenta" => [255, 0, 255],
        "red" => [255, 0, 0],
        "maroon" => [160, 30, 30],
        "purple" => [160, 60, 200],
        "dark blue" => [60, 60, 200],
        "blue" => [70, 100, 255],
        "cyan" => [0, 255, 255],
        "teal" => [0, 140, 140],
        "green" => [0, 255, 0],
        "dark green" => [0, 130, 40],
        "brown" => [160, 110, 70],
        _ => return None,
    })
}

/// A signed or unsigned ARGB number.
fn argb(s: &str) -> Option<[u8; 3]> {
    let [.., r, g, b] = s.trim().parse::<i64>().ok()?.to_be_bytes();
    Some([r, g, b])
}

fn color(kind: &str, detail: &[Element]) -> [u8; 3] {
    let find = |n: &str, a: &str| {
        let mut e = detail.iter().filter(|e| e.name == n);
        e.find_map(|e| e.get(a))
    };
    if kind.starts_with("a-") {
        if let Some(c) = find("__group", "name").and_then(team) {
            return c;
        }
        return match kind.as_bytes().get(2) {
            Some(b'f' | b'a') => [128, 224, 255],
            Some(b'h' | b's' | b'j' | b'k') => [255, 80, 80],
            Some(b'n') => [128, 255, 128],
            _ => [255, 255, 128],
        };
    }
    if kind.starts_with("b-a") {
        return [255, 0, 0];
    }
    find("strokeColor", "value")
        .or_else(|| find("color", "argb"))
        .and_then(argb)
        .unwrap_or([255; 3])
}

fn on_earth(lat: f64, lon: f64) -> Option<LatLon> {
    ((-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon))
        .then_some(LatLon { lat, lon })
}

/// An ellipse on the ground: half axes in metres, `angle` the major axis' bearing.
fn ellipse(c: LatLon, major: f64, minor: f64, angle: f64) -> Vec<LatLon> {
    const N: usize = 72;
    let ring = (0..=N).map(|i| {
        let a = (i % N) as f64 / N as f64 * std::f64::consts::TAU;
        let (y, x) = (major * a.cos(), minor * a.sin());
        let (dist, bearing) = (x.hypot(y) / 6_371_000.0, x.atan2(y) + angle.to_radians());
        let lat = c.lat.to_radians();
        let s = lat.sin() * dist.cos() + lat.cos() * dist.sin() * bearing.cos();
        let dlon = (bearing.sin() * dist.sin() * lat.cos()).atan2(dist.cos() - lat.sin() * s);
        LatLon {
            lat: s.clamp(-1.0, 1.0).asin().to_degrees(),
            lon: (c.lon + dlon.to_degrees() + 180.0).rem_euclid(360.0) - 180.0,
        }
    });
    ring.collect()
}

fn shapes(kind: &str, at: LatLon, detail: &[Element]) -> Vec<Vec<LatLon>> {
    let mut v: Vec<Vec<LatLon>> = detail
        .iter()
        .filter(|e| e.name == "ellipse")
        .take(20)
        .filter_map(|e| {
            let ok = |r: &f64| *r > 0.0 && *r <= MAX_RADIUS;
            let (a, b) = (e.num("major").filter(ok)?, e.num("minor").filter(ok)?);
            Some(ellipse(at, a, b, e.num("angle").unwrap_or(0.0)))
        })
        .collect();
    if kind.starts_with("u-d") || kind.starts_with("b-m-r") {
        // "lat,lon" or "lat,lon,height"
        let mut line: Vec<LatLon> = detail
            .iter()
            .filter(|e| e.name == "link")
            .filter_map(|e| {
                let mut n = e.get("point")?.split(',').map(|x| x.trim().parse::<f64>());
                on_earth(n.next()?.ok()?, n.next()?.ok()?)
            })
            .take(MAX_POINTS)
            .collect();
        // a rectangle is sent as its corners; other closed shapes repeat the first point
        if kind.starts_with("u-d-r") && line.len() > 2 {
            line.push(line[0]);
        }
        if line.len() > 1 {
            v.push(line);
        }
    }
    v
}

/// Make sense of one datagram, received at `now`.
fn read(d: &[u8], now: f64) -> Option<Action> {
    let r = match d {
        // TAK protocol on a mesh network: 0xBF, version, 0xBF, message
        [0xbf, 0, 0xbf, xml @ ..] => from_xml(std::str::from_utf8(xml).ok()?)?,
        [0xbf, 1, 0xbf, message @ ..] => from_proto(message)?,
        _ => {
            let s = std::str::from_utf8(d).ok()?;
            from_xml(
                s.trim_start_matches('\u{feff}')
                    .trim_matches(['\0', ' ', '\r', '\n']),
            )?
        }
    };
    let find = |n: &'static str| r.detail.iter().filter(move |e| e.name == n);
    if r.kind == "t-x-d-d" {
        let uid = find("link").find_map(|e| e.get("uid"))?;
        return Some(Action::Remove(uid.to_string()));
    }
    let cancelled = find("emergency").any(|e| e.get("cancel") == Some("true"));
    if r.kind == "b-a-o-can" || cancelled {
        return Some(Action::Remove(r.uid));
    }
    // a device that doesn't know where it is says 0, 0
    if !mapped(&r.kind) || (r.lat == 0.0 && r.lon == 0.0) {
        return None;
    }
    // the sender's clock may be wrong, so only the difference counts
    let life = r.life.unwrap_or(300.0);
    if life <= 0.0 {
        return None;
    }
    let at = on_earth(r.lat, r.lon)?;
    let name = find("contact").find_map(|e| e.get("callsign"));
    let name = clean(&name.unwrap_or(&r.uid).replace('\n', " "), 200);
    let by = find("creator")
        .find_map(|e| e.get("callsign"))
        .or_else(|| find("link").find_map(|e| e.get("parent_callsign")));
    let (day, h) = utc_text(now);
    let mut text = format!(
        "{}, from TAK, received {day} {}Z",
        kind_text(&r.kind),
        &h[..5]
    );
    if let Some(by) = by {
        text += &format!("\nPlaced by {}", clean(&by.replace('\n', " "), 80));
    }
    for e in find("remarks").take(3) {
        let s = clean(&e.text, 4000);
        if !s.is_empty() {
            text += &format!("\n{s}");
        }
    }
    text += "\nUnverified: shown as it was sent. Anyone on the network can send TAK markers.";
    let anchor = find("link").find(|e| e.get("relation") == Some("p-p-CenterAnchor"));
    let parent = anchor.and_then(|e| e.get("uid")).map(String::from);
    let ce_m = if (0.0..900_000.0).contains(&r.ce) {
        r.ce
    } else {
        0.0
    };
    Some(Action::Show(Box::new(Item {
        mark: Mark {
            kind: MarkKind::Tak,
            call: name,
            place: Place { at, ce_m },
            t: now,
            rgb: color(&r.kind, &r.detail),
            text,
            lines: Arc::new(shapes(&r.kind, at, &r.detail)),
            uid: r.uid,
        },
        parent,
        expires: now + life,
    })))
}

// ------------------------------------------------------------------------------------------------

/// A UDP socket on `port` that lets other programs on this computer (WinTAK, say) use the port
/// too, if they do the same. The standard library can't ask for that.
fn shared_socket(port: u16) -> std::io::Result<UdpSocket> {
    use std::os::raw::{c_int, c_void};
    let fail = std::io::Error::last_os_error;
    let on: c_int = 1;
    let on_ptr = (&raw const on).cast::<c_void>();
    let mut addr = [0u8; 16]; // sockaddr_in: any address, this port
    addr[2..4].copy_from_slice(&port.to_be_bytes());

    #[cfg(unix)]
    {
        use std::os::fd::FromRawFd;
        extern "C" {
            fn socket(domain: c_int, kind: c_int, protocol: c_int) -> c_int;
            fn setsockopt(s: c_int, level: c_int, name: c_int, v: *const c_void, n: u32) -> c_int;
            fn bind(s: c_int, addr: *const c_void, n: u32) -> c_int;
            fn fcntl(s: c_int, cmd: c_int, ...) -> c_int;
        }
        // SOL_SOCKET, and the options that share a port
        #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
        let (level, options) = (0xffff, &[0x4, 0x200][..]); // SO_REUSEADDR, SO_REUSEPORT
        #[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "freebsd")))]
        let (level, options) = (1, &[2][..]); // SO_REUSEADDR
        if cfg!(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd"
        )) {
            addr[0] = 16; // sin_len
            addr[1] = 2; // AF_INET
        } else {
            addr[..2].copy_from_slice(&2u16.to_ne_bytes());
        }
        // SAFETY: plain C calls; the pointers are to live values of the sizes given, and the
        // descriptor is owned by the UdpSocket from here on.
        unsafe {
            let fd = socket(2, 2, 0); // AF_INET, SOCK_DGRAM
            if fd < 0 {
                return Err(fail());
            }
            let s = UdpSocket::from_raw_fd(fd);
            fcntl(fd, 2, 1 as c_int); // F_SETFD, FD_CLOEXEC
            for &o in options {
                if setsockopt(fd, level, o, on_ptr, 4) != 0 {
                    return Err(fail());
                }
            }
            if bind(fd, addr.as_ptr().cast(), 16) != 0 {
                return Err(fail());
            }
            Ok(s)
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::{FromRawSocket, RawSocket};
        #[link(name = "ws2_32")]
        extern "system" {
            fn socket(domain: c_int, kind: c_int, protocol: c_int) -> usize;
            fn setsockopt(s: usize, level: c_int, name: c_int, v: *const c_void, n: c_int)
                -> c_int;
            fn bind(s: usize, addr: *const c_void, n: c_int) -> c_int;
        }
        // the standard library starts Winsock when it makes its first socket
        drop(UdpSocket::bind("127.0.0.1:0")?);
        addr[..2].copy_from_slice(&2u16.to_ne_bytes());
        // SAFETY: as above.
        unsafe {
            let h = socket(2, 2, 0);
            if h == usize::MAX {
                return Err(fail());
            }
            let s = UdpSocket::from_raw_socket(h as RawSocket);
            // SOL_SOCKET, SO_REUSEADDR
            if setsockopt(h, 0xffff, 4, on_ptr, 4) != 0 || bind(h, addr.as_ptr().cast(), 16) != 0 {
                return Err(fail());
            }
            Ok(s)
        }
    }
}

/// What the listening thread and the interface share.
#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    /// Events not yet taken.
    queue: Mutex<Vec<Action>>,
    /// Why we can't listen, if we can't.
    error: Mutex<Option<String>>,
}

fn open() -> std::io::Result<UdpSocket> {
    let s = shared_socket(PORT)?;
    s.join_multicast_v4(&GROUP, &Ipv4Addr::UNSPECIFIED)?;
    Ok(s)
}

fn listen(sh: &Shared, open: impl Fn() -> std::io::Result<UdpSocket>) {
    const TICK: Duration = Duration::from_millis(300);
    let mut buf = vec![0; 65_536];
    let stopped = || sh.stop.load(Ordering::Relaxed);
    while !stopped() {
        let r = open().and_then(|s| {
            s.set_read_timeout(Some(TICK))?;
            *sh.error.lock().unwrap() = None;
            let mut heard = std::time::Instant::now();
            while !stopped() && heard.elapsed() < QUIET {
                match s.recv(&mut buf) {
                    Ok(n) => {
                        heard = std::time::Instant::now();
                        if let Some(a) = read(&buf[..n], utc()) {
                            let mut q = sh.queue.lock().unwrap();
                            if q.len() < QUEUE {
                                q.push(a);
                            }
                        }
                    }
                    Err(e) => match e.kind() {
                        std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                        | std::io::ErrorKind::ConnectionReset => {}
                        _ => return Err(e),
                    },
                }
            }
            Ok(())
        });
        if let Err(e) = r {
            let why = if e.kind() == std::io::ErrorKind::AddrInUse {
                "another program on this computer is using it".to_string()
            } else {
                e.to_string()
            };
            *sh.error.lock().unwrap() =
                Some(format!("can't listen for TAK on UDP port {PORT}: {why}"));
            let until = std::time::Instant::now() + RETRY;
            while !stopped() && std::time::Instant::now() < until {
                std::thread::sleep(TICK);
            }
        }
    }
}

/// Markers received from TAK devices.
#[derive(Default)]
pub struct Incoming {
    items: HashMap<String, Item>,
    shared: Option<Arc<Shared>>,
}

impl Drop for Incoming {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Incoming {
    fn stop(&mut self) {
        if let Some(s) = self.shared.take() {
            s.stop.store(true, Ordering::Relaxed);
        }
        self.items.clear();
    }

    fn start(&mut self, open: impl Fn() -> std::io::Result<UdpSocket> + Send + 'static) {
        let sh = Arc::new(Shared::default());
        self.shared = Some(sh.clone());
        std::thread::spawn(move || listen(&sh, open));
    }

    /// Start or stop listening as the operator chose, and take what has arrived. `own` says if a
    /// marker is one that we sent (multicast comes back to the sender).
    pub fn poll(&mut self, on: bool, now: f64, own: impl Fn(&str) -> bool) {
        match (&self.shared, on) {
            (None, false) => return,
            (Some(_), false) => return self.stop(),
            (None, true) => self.start(open),
            (Some(_), true) => {}
        }
        let new = self
            .shared
            .as_ref()
            .map(|s| std::mem::take(&mut *s.queue.lock().unwrap()));
        for a in new.unwrap_or_default() {
            self.take(a, &own);
        }
        self.items.retain(|_, i| i.expires > now);
    }

    fn take(&mut self, a: Action, own: impl Fn(&str) -> bool) {
        match a {
            Action::Remove(uid) => self
                .items
                .retain(|k, i| *k != uid && i.parent.as_ref() != Some(&uid)),
            Action::Show(i) => {
                let uid = i.mark.uid.clone();
                if own(&uid) {
                    return;
                }
                if self.items.len() >= KEEP && !self.items.contains_key(&uid) {
                    let oldest = self
                        .items
                        .iter()
                        .min_by(|a, b| a.1.mark.t.total_cmp(&b.1.mark.t))
                        .map(|(k, _)| k.clone());
                    self.items.remove(&oldest.unwrap_or_default());
                }
                self.items.insert(uid, *i);
            }
        }
    }

    pub fn marks(&self) -> impl Iterator<Item = &Mark> {
        self.items.values().map(|i| &i.mark)
    }

    /// One line for the operator; empty when off.
    pub fn status(&self) -> String {
        let Some(s) = &self.shared else {
            return String::new();
        };
        if let Some(e) = &*s.error.lock().unwrap() {
            return e.clone();
        }
        format!("listening; {} received items on the map", self.items.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: f64 = 1_794_960_000.0; // 2026-11-18 00:00 UTC

    fn event(uid: &str, kind: &str, point: &str, detail: &str) -> String {
        format!(
            "<?xml version='1.0' encoding='UTF-8' standalone='yes'?>\n<event version='2.0' \
             uid='{uid}' type='{kind}' how='h-e' time='2026-11-01T14:53:05.000Z' \
             start='2026-11-01T14:53:05.000Z' stale='2026-11-01T14:58:05.500Z'>\
             <point {point} hae='9999999.0' le='9999999.0'/><detail>{detail}</detail></event>"
        )
    }

    fn show(d: &[u8]) -> Item {
        match read(d, NOW) {
            Some(Action::Show(i)) => *i,
            a => panic!("{a:?}"),
        }
    }

    const AT: &str = "lat='38.04' lon='-84.5' ce='12.0'";

    #[test]
    fn times() {
        assert_eq!(time("2026-11-18T00:00:00Z"), Some(NOW));
        assert_eq!(time("1970-01-01T00:00:01.500Z"), Some(1.5));
        assert_eq!(time("2024-02-29T12:00:00.000Z"), Some(1_709_208_000.0));
        for bad in [
            "",
            "Z",
            "2026-11-18",
            "2026-13-01T00:00:00Z",
            "aTbZ",
            "NaN-1-1T0:0:0Z",
        ] {
            assert_eq!(time(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_marker() {
        let x = event(
            "m1",
            "b-m-p-s-m",
            AT,
            "<!-- > --><color argb='-65536'/><contact callsign='A &lt;1&gt; &#x26; B'/>\
             <remarks>Two\n<![CDATA[<lines>]]></remarks><creator callsign='Bob\u{202e}'/>",
        );
        let i = show(x.as_bytes());
        assert_eq!(
            (i.mark.call.as_str(), i.mark.rgb),
            ("A <1> & B", [255, 0, 0])
        );
        assert_eq!((i.mark.place.at.lat, i.mark.place.at.lon), (38.04, -84.5));
        assert_eq!(i.mark.place.ce_m, 12.0);
        assert_eq!(i.expires, NOW + 300.5, "by the sender's clock, not ours");
        assert!(i.mark.text.contains("Two\n<lines>"), "{}", i.mark.text);
        assert!(i.mark.text.contains("Placed by Bob\n"), "{}", i.mark.text);
        assert!(i.mark.text.contains("Unverified"));
        assert_eq!(
            (clean("abc", 3), clean("abcd", 3)),
            ("abc".into(), "abc…".into())
        );
        assert!(i.mark.lines.is_empty());
    }

    #[test]
    fn our_own_events_can_be_read() {
        // what `tak` sends is what this reads: another Dispatch's reports show up
        let mut t = crate::tak::Tak::new(None);
        let to = UdpSocket::bind("127.0.0.1:0").unwrap();
        to.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let s = crate::tak::TakSettings {
            on: true,
            addr: to.local_addr().unwrap().to_string(),
            stations: false,
            hours: 24.0,
        };
        t.test(&s, "FM16", NOW).unwrap();
        let mut b = [0; 4096];
        let n = to.recv(&mut b).unwrap();
        let i = show(&b[..n]);
        assert_eq!(i.mark.call, "Dispatch test");
        assert_eq!(i.expires, NOW + 300.0);
        t.remove_all(&s, NOW);
        let n = to.recv(&mut b).unwrap();
        assert!(matches!(read(&b[..n], NOW), Some(Action::Remove(u)) if u == i.mark.uid));
    }

    #[test]
    fn shapes_as_sent() {
        let ring = event(
            "m1.ring",
            "u-d-c-c",
            AT,
            "<shape><ellipse major='1000' minor='1000' angle='360'/><link uid='m1' type='a-h-G' \
             relation='p-p-CenterAnchor'/></shape><strokeColor value='-2818048'/>",
        );
        let i = show(ring.as_bytes());
        assert_eq!(i.parent.as_deref(), Some("m1"));
        assert_eq!(i.mark.rgb, [0xd5, 0, 0]);
        let l = &i.mark.lines[0];
        assert_eq!(l.first(), l.last());
        for p in l {
            let (km, _) = crate::geo::distance_bearing(i.mark.place.at, *p);
            assert!((km - 1.0).abs() < 1e-3, "{km}");
        }
        // the long axis points where it should
        let e = ellipse(i.mark.place.at, 5000.0, 1000.0, 90.0);
        let (km, deg) = crate::geo::distance_bearing(i.mark.place.at, e[0]);
        assert!(
            (km - 5.0).abs() < 0.01 && (deg - 90.0).abs() < 0.1,
            "{km} {deg}"
        );

        let links = "<link point='38,-84'/><link point='39,-84,0'/><link point='39,-85'/>\
                     <link point='99,0'/><link point='x'/>";
        let n = |kind| show(event("s", kind, AT, links).as_bytes()).mark.lines[0].len();
        assert_eq!((n("u-d-f"), n("u-d-r"), n("b-m-r")), (3, 4, 3));
        // too big, or no size
        for r in ["1e9", "0", "-5", "NaN", "x"] {
            let x = format!("<shape><ellipse major='{r}' minor='{r}'/></shape>");
            assert!(show(event("c", "u-d-c-c", AT, &x).as_bytes())
                .mark
                .lines
                .is_empty());
        }
    }

    fn put(o: &mut Vec<u8>, field: u8, data: &[u8]) {
        o.push(field << 3 | 2);
        let mut n = data.len();
        while n >= 0x80 {
            o.push(n as u8 | 0x80);
            n >>= 7;
        }
        o.push(n as u8);
        o.extend(data);
    }

    fn proto() -> Vec<u8> {
        let (mut contact, mut group, mut detail) = (vec![], vec![], vec![]);
        put(&mut contact, 1, b"192.168.1.2:4242:tcp");
        put(&mut contact, 2, b"ALPHA-1");
        put(&mut group, 1, b"Dark Blue");
        let xml = format!(
            "<remarks>{}</remarks><uid Droid=\"ALPHA-1\"/>",
            "hello ".repeat(40)
        );
        put(&mut detail, 1, xml.as_bytes());
        put(&mut detail, 2, &contact);
        put(&mut detail, 3, &group);
        let mut ev = vec![];
        put(&mut ev, 1, b"a-f-G-U-C");
        put(&mut ev, 5, b"ANDROID-1");
        for (f, ms) in [(6, 1_794_960_000_000u64), (8, 1_794_960_075_000)] {
            ev.push(f << 3);
            let mut x = ms;
            while x >= 0x80 {
                ev.push(x as u8 | 0x80);
                x >>= 7;
            }
            ev.push(x as u8);
        }
        for (f, x) in [(10, 38.04f64), (11, -84.5), (13, 9_999_999.0)] {
            ev.push(f << 3 | 1);
            ev.extend(x.to_le_bytes());
        }
        put(&mut ev, 15, &detail);
        let mut m = vec![0xbf, 1, 0xbf];
        put(&mut m, 1, &[0x08, 0x01]);
        put(&mut m, 2, &ev);
        m
    }

    #[test]
    fn protocol_version_1() {
        let i = show(&proto());
        assert_eq!(
            (i.mark.uid.as_str(), i.mark.call.as_str()),
            ("ANDROID-1", "ALPHA-1")
        );
        assert_eq!((i.mark.place.at.lat, i.mark.place.at.lon), (38.04, -84.5));
        assert_eq!(i.mark.place.ce_m, 0.0, "unknown");
        assert_eq!(i.mark.rgb, [60, 60, 200]);
        assert_eq!(i.expires, NOW + 75.0);
        assert!(i.mark.text.contains("Friendly, ground") && i.mark.text.contains("hello hello"));
    }

    #[test]
    fn what_is_not_for_the_map() {
        let none = |x: String| assert!(read(x.as_bytes(), NOW).is_none(), "{x}");
        none(event("c", "b-t-f", AT, "<remarks>chat</remarks>"));
        none(event("p", "t-x-c-t", AT, ""));
        none(event(
            "n",
            "a-f-G",
            "lat='0.0' lon='0.0' ce='9999999.0'",
            "",
        ));
        none(event("n", "a-f-G", "lat='91' lon='0'", ""));
        none(event("n", "a-f-G", "lat='NaN' lon='1'", ""));
        none(event("o", "a-f-G", AT, "").replace("14:58", "14:50")); // stale when sent
        none(event("x", "a-f-G", AT, "<b>"));
        none("<!DOCTYPE x [<!ENTITY a 'b'>]><event/>".into());
        none(String::new());
        let gone =
            |x: String| matches!(read(x.as_bytes(), NOW), Some(Action::Remove(u)) if u == "e");
        assert!(gone(event(
            "e",
            "b-a-o-can",
            AT,
            "<emergency cancel='true'>A</emergency>"
        )));
        let far = event(
            "z",
            "t-x-d-d",
            "lat='0' lon='0'",
            "<link uid='e'/><__forcedelete/>",
        );
        assert!(gone(far));
    }

    #[test]
    fn damaged_input_does_no_harm() {
        let xml = event(
            "m",
            "u-d-c-c",
            AT,
            "<shape><ellipse major='9' minor='9'/></shape>&#x;é",
        );
        let mut seed = 1u32;
        let mut random = |n: usize| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as usize % n
        };
        for good in [xml.into_bytes(), proto()] {
            for n in 0..good.len() {
                let _ = read(&good[..n], NOW);
            }
            for _ in 0..50_000 {
                let mut d = good.clone();
                for _ in 0..=random(4) {
                    let i = random(d.len());
                    d[i] = random(256) as u8;
                }
                let _ = read(&d, NOW);
            }
        }
    }

    #[test]
    fn kept_removed_and_forgotten() {
        let mut t = Incoming::default();
        let own = |u: &str| u == "mine";
        let put = |t: &mut Incoming, x: String| t.take(read(x.as_bytes(), NOW).unwrap(), own);
        let ring = "<link uid='m' relation='p-p-CenterAnchor'/>";
        put(&mut t, event("m", "a-h-G", AT, ""));
        put(&mut t, event("m", "a-h-G", AT, "<contact callsign='new'/>"));
        put(&mut t, event("m.ring", "u-d-c-c", AT, ring));
        put(&mut t, event("mine", "a-f-G", AT, ""));
        put(&mut t, event("other", "a-f-G", AT, ""));
        assert_eq!(t.items.len(), 3);
        assert!(t.marks().any(|m| m.call == "new"));
        put(&mut t, event("d", "t-x-d-d", AT, "<link uid='m'/>"));
        assert_eq!(t.marks().map(|m| &m.uid[..]).collect::<Vec<_>>(), ["other"]);
        for i in 0..KEEP + 5 {
            put(&mut t, event(&format!("n{i}"), "a-f-G", AT, ""));
        }
        assert_eq!(t.items.len(), KEEP);
    }

    #[test]
    fn over_the_network() {
        let probe = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        // two programs can share the port
        let other = shared_socket(port).unwrap();
        let second = shared_socket(port).unwrap();
        drop((other, second));
        let mut t = Incoming::default();
        t.start(move || shared_socket(port));
        let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let x = event("m", "a-h-G", AT, "");
        let end = std::time::Instant::now() + Duration::from_secs(10);
        while t.items.is_empty() && std::time::Instant::now() < end {
            let _ = tx.send_to(x.as_bytes(), ("127.0.0.1", port));
            std::thread::sleep(Duration::from_millis(20));
            t.poll(true, NOW, |_| false);
        }
        assert_eq!(t.items.len(), 1);
        assert!(t.status().starts_with("listening; 1 "), "{}", t.status());
        t.poll(true, utc() + 400.0, |_| false);
        assert!(t.items.is_empty(), "stale");
        t.poll(false, NOW, |_| false);
        assert_eq!(t.status(), "");
    }

    /// Events saved from other programs: COT_FILE=... cargo test -- --ignored --nocapture
    #[test]
    #[ignore]
    fn real_events() {
        let all = std::fs::read_to_string(std::env::var("COT_FILE").unwrap()).unwrap();
        for x in all.split("<?xml").skip(1) {
            let x = &x[..x.find("</event>").unwrap() + 8];
            match read(format!("<?xml{x}").as_bytes(), NOW) {
                Some(Action::Show(i)) => println!(
                    "{} | {} | {:?} | {:?} points | {:.0} h | parent {:?}",
                    i.mark.uid,
                    i.mark.call,
                    i.mark.rgb,
                    i.mark.lines.iter().map(Vec::len).collect::<Vec<_>>(),
                    (i.expires - NOW) / 3600.0,
                    i.parent
                ),
                a => println!("{a:?}"),
            }
        }
    }
}
