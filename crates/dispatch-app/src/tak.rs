// SPDX-License-Identifier: GPL-3.0-or-later
//! Reports heard on the air as markers on a TAK map (ATAK, WinTAK, ...): Cursor on Target (CoT)
//! events sent over UDP, to every TAK device on the local network (ATAK's multicast group) or to
//! one address. Nothing needs installing in TAK. Off unless the operator turns it on.
//!
//! A report is placed at the location it gives, else at the grid its sender last gave on the
//! air, and says which. Grids from licence data are never used. Markers carry their error
//! radius and say that anyone can transmit under any callsign.
//!
//! The CoT events follow JS8-Tactical (`Cot.kt`, `AtakBridge.kt`; S2 Underground, GPL-3.0).

use crate::geo::{maidenhead, LatLon, parse_location, precision_text, Place};
use crate::cot::Incoming;
use crate::js8msg::Js8Msg;
use crate::op::{is_call, is_grid, Heard};
use crate::report::{self, Report};
use crate::session::utc_text;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};

/// ATAK's "mesh SA" multicast group: every TAK device on the network listens to it.
pub const MESH: &str = "239.2.3.1:6969";
const SPOT: &str = "b-m-p-s-m";
const UID: &str = "Dispatch";
/// Markers are sent again this often, for TAK devices that joined later.
const RESEND_S: f64 = 600.0;
/// After a network error, try again this much later.
const RETRY_S: f64 = 30.0;
/// Most reports kept, and most sent markers remembered for "remove".
const KEEP: usize = 2000;
const KEEP_UIDS: usize = 4000;
const DAY_S: f64 = 86_400.0;

// ATAK's spot-map colours (signed ARGB)
const RED: i32 = -65_536;
const YELLOW: i32 = -256;
const GREEN: i32 = -16_711_936;
const CYAN: i32 = -16_711_681;
const MAGENTA: i32 = -65_281;
const WHITE: i32 = -1;

/// What a mark on Dispatch's own map is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum MarkKind {
    /// A station heard that gave no grid, at its licence address (approximate).
    Licence,
    /// A station at the grid it gave.
    Station,
    /// A marker or shape received from a TAK device (see `cot`).
    Tak,
    /// A flight restriction from the FAA (see `tfr`).
    Tfr,
    Report,
}

/// Something heard, for Dispatch's own map.
#[derive(Clone, Debug, PartialEq)]
pub struct Mark {
    pub uid: String,
    pub kind: MarkKind,
    pub call: String,
    pub place: Place,
    pub t: f64,
    pub rgb: [u8; 3],
    /// What it says, several lines.
    pub text: String,
    /// Lines and outlines, for something larger than a point.
    pub lines: Arc<Vec<Vec<LatLon>>>,
}

/// What the operator chose.
#[derive(Clone, Debug, PartialEq)]
pub struct TakSettings {
    pub on: bool,
    /// "host:port".
    pub addr: String,
    /// Also send stations heard, at their grids.
    pub stations: bool,
    /// Hours until a marker goes stale in TAK.
    pub hours: f64,
}

#[derive(Clone, Debug, PartialEq)]
struct Point {
    uid: String,
    name: String,
    place: Place,
    /// When it was heard, UTC.
    t: f64,
    argb: i32,
    remarks: String,
}

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o += "&amp;",
            '<' => o += "&lt;",
            '>' => o += "&gt;",
            '"' => o += "&quot;",
            '\'' => o += "&apos;",
            '\n' => o += "&#10;",
            c if c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}') => o.push(' '),
            c => o.push(c),
        }
    }
    o
}

fn iso(t: f64) -> String {
    let (d, h) = utc_text(t);
    format!("{d}T{h}.000Z")
}

fn head(uid: &str, kind: &str, now: f64, stale: f64) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
         <event version=\"2.0\" uid=\"{}\" type=\"{kind}\" how=\"h-g-i-g-o\" \
         time=\"{n}\" start=\"{n}\" stale=\"{}\">",
        esc(uid),
        iso(stale),
        n = iso(now),
    )
}

fn event_xml(p: &Point, now: f64, stale: f64) -> String {
    format!(
        "{}<point lat=\"{:.7}\" lon=\"{:.7}\" hae=\"9999999.0\" ce=\"{:.1}\" le=\"9999999.0\"/>\
         <detail><status readiness=\"true\"/><contact callsign=\"{}\"/><color argb=\"{c}\"/>\
         <usericon iconsetpath=\"COT_MAPPING_SPOTMAP/{SPOT}/{c}\"/>\
         <precisionlocation altsrc=\"???\" geopointsrc=\"???\"/>\
         <remarks>{}</remarks></detail></event>",
        head(&p.uid, SPOT, now, stale),
        p.place.at.lat,
        p.place.at.lon,
        p.place.ce_m,
        esc(&p.name),
        esc(&p.remarks),
        c = p.argb,
    )
}

/// TAK's remote delete: takes the marker off every map that has it.
fn delete_xml(uid: &str, now: f64) -> String {
    format!(
        "{}<point lat=\"0.0\" lon=\"0.0\" hae=\"9999999.0\" ce=\"9999999.0\" le=\"9999999.0\"/>\
         <detail><link uid=\"{}\" relation=\"none\" type=\"none\"/><__forcedelete/></detail></event>",
        head(&format!("{uid}.delete"), "t-x-d-d", now, now + 20.0),
        esc(uid),
    )
}

fn color(r: &Report) -> i32 {
    let s = r.get("S").unwrap_or("");
    let is = |p: &str| s.starts_with(p);
    match r.kind.tag {
        "CHECKIN" if is("EMERG") => RED,
        "CHECKIN" if is("NEED") => YELLOW,
        "CHECKIN" if is("GOOD") => GREEN,
        "SITREP" if is("RED") => RED,
        "SITREP" if is("AMBER") => YELLOW,
        "SITREP" if is("GREEN") => GREEN,
        "SPOT" | "SALUTE" => MAGENTA,
        "JAM" => YELLOW,
        _ => CYAN,
    }
}

fn uid(parts: &[&str]) -> String {
    let s = format!("{UID}.{}", parts.join("."));
    s.chars()
        .map(|c| match c {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '.' | '_' | '/' | '-' => c,
            _ => '_',
        })
        .collect()
}

/// FNV-1a. The same report heard twice (or by two stations) is one marker.
fn hash(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ b as u64).wrapping_mul(0x0100_0000_01b3)
    })
}

/// The grid a station last gave on the air.
#[derive(Clone, Debug)]
struct Station {
    grid: String,
    place: Place,
    t: f64,
    mode: &'static str,
}

/// A report heard; `place` and `how` are empty until we know where it goes.
struct Entry {
    from: String,
    report: Report,
    t: f64,
    mode: &'static str,
    place: Option<(Place, String)>,
}

impl Entry {
    fn uid(&self) -> String {
        let h = format!("{:016x}", hash(&self.report.encode()));
        uid(&[&self.from, self.report.kind.tag, &h])
    }

    fn point(&self) -> Option<Point> {
        let (place, how) = self.place.clone()?;
        let (r, from, mode) = (&self.report, &self.from, self.mode);
        let status = r
            .get("S")
            .filter(|_| matches!(r.kind.tag, "CHECKIN" | "SITREP"))
            .map(|s| format!(" ({s})"))
            .unwrap_or_default();
        let (d, h) = utc_text(self.t);
        let mut lines = vec![
            format!(
                "{} from {from}, heard on {mode} {d} {}Z",
                r.kind.title,
                &h[..5]
            ),
            "Unverified: heard over the radio. Anyone can send under any callsign.".into(),
        ];
        for (k, label) in r.kind.fields {
            if let Some(v) = r.get(k) {
                lines.push(format!("{label}: {v}"));
            }
        }
        lines.push(how);
        lines.push(format!("Raw: {}", r.encode()));
        Some(Point {
            uid: self.uid(),
            name: format!("{} {from}{status} ({mode})", r.kind.tag),
            place,
            t: self.t,
            argb: color(r),
            remarks: lines.join("\n"),
        })
    }
}

/// Parts of a chained Dispatch message (SPEC.md 5.7) as they arrive.
struct Chain {
    from: String,
    to: Option<String>,
    next: u8,
    text: String,
}

struct Job {
    addr: String,
    events: Vec<String>,
}

#[derive(Default)]
struct Net {
    sent: usize,
    /// The last error and when.
    error: Option<(String, f64)>,
}

/// Reports and stations heard, and the sending of them to TAK.
#[derive(Default)]
pub struct Tak {
    reports: Vec<Entry>,
    heard: HashMap<String, Station>,
    /// Every station heard, with or without a grid: when, and in which mode.
    calls: HashMap<String, (f64, &'static str)>,
    chains: Vec<Chain>,
    /// Markers sent: what they said and when.
    sent: HashMap<String, (Point, f64)>,
    /// Where they went.
    addr: String,
    /// Every marker sent, to remove them later; also kept in `file`.
    uids: Vec<String>,
    file: Option<PathBuf>,
    /// What was heard before this was removed from TAK by the operator.
    since: f64,
    tx: Option<mpsc::Sender<Job>>,
    net: Arc<Mutex<Net>>,
    incoming: Incoming,
}

fn sender(rx: mpsc::Receiver<Job>, net: Arc<Mutex<Net>>) {
    for job in rx {
        let r = send_all(&job);
        let mut g = net.lock().unwrap();
        match r {
            Ok(()) => {
                g.sent += job.events.len();
                g.error = None;
            }
            Err(e) => {
                let e = format!("sending to {} failed: {e}", job.addr);
                g.error = Some((e, crate::session::utc()));
            }
        }
    }
}

fn send_all(job: &Job) -> std::io::Result<()> {
    let to: SocketAddr = job
        .addr
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| std::io::Error::other("no such address"))?;
    let s = UdpSocket::bind(if to.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" })?;
    if to.is_ipv4() && to.ip().is_multicast() {
        s.set_multicast_ttl_v4(16)?;
    }
    for (i, e) in job.events.iter().enumerate() {
        if i > 0 {
            // UDP has no flow control: don't flood the receiver
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        s.send_to(e.as_bytes(), to)?;
    }
    Ok(())
}

impl Tak {
    /// `file` remembers the markers sent, so they can be removed after a restart.
    pub fn new(file: Option<PathBuf>) -> Tak {
        let mut uids: Vec<String> = file
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|s| s.lines().map(String::from).collect())
            .unwrap_or_default();
        uids.drain(..uids.len().saturating_sub(KEEP_UIDS));
        Tak {
            uids,
            file,
            ..Tak::default()
        }
    }

    fn note_call(&mut self, call: &str, mode: &'static str, t: f64) {
        if is_call(call) {
            self.calls.insert(call.to_string(), (t, mode));
        }
    }

    /// Forget what is older than `hours` (grids are kept a week, to place later reports).
    pub fn prune(&mut self, hours: f64, now: f64) {
        let keep = hours * 3600.0;
        self.heard
            .retain(|_, h| now - h.t < (7.0 * DAY_S).max(keep));
        self.calls.retain(|_, c| now - c.0 < keep);
        self.reports.retain(|r| now - r.t < keep);
    }

    /// Reports and stations heard in the last `hours`, for Dispatch's own map.
    pub fn marks(&self, hours: f64, now: f64) -> Vec<Mark> {
        let fresh = |t: f64| now - t < hours * 3600.0;
        let mut v = Vec::new();
        for r in self.reports.iter().filter(|r| fresh(r.t)) {
            if let Some(p) = r.point() {
                let [_, red, green, blue] = p.argb.to_be_bytes();
                v.push(Mark {
                    uid: p.uid,
                    kind: MarkKind::Report,
                    call: r.from.clone(),
                    place: p.place,
                    t: r.t,
                    rgb: [red, green, blue],
                    text: p.remarks,
                    lines: Arc::default(),
                });
            }
        }
        for (call, &(t, mode)) in self.calls.iter().filter(|(_, c)| fresh(c.0)) {
            let (d, h) = utc_text(t);
            let heard = format!("{call}, last heard on {mode} {d} {}Z", &h[..5]);
            let (kind, place, how) = if let Some(s) = self.heard.get(call) {
                let (p, how) = station_place(s);
                (MarkKind::Station, p, how)
            } else {
                let Some(g) = crate::callgrid::lookup(call) else {
                    continue;
                };
                let Some(p) = maidenhead(&g) else { continue };
                let how = format!(
                    "Approximate: grid {g} is its FCC licence address. It gave no grid on the \
                     air and may be somewhere else."
                );
                (MarkKind::Licence, p, how)
            };
            v.push(Mark {
                uid: uid(&["station", call]),
                kind,
                call: call.clone(),
                place,
                t,
                rgb: [255; 3],
                text: format!("{heard}\n{how}"),
                lines: Arc::default(),
            });
        }
        // a report that another Dispatch heard too is already there
        let ours: HashSet<String> = v.iter().map(|m| m.uid.clone()).collect();
        v.extend(
            self.incoming
                .marks()
                .filter(|m| !ours.contains(&m.uid))
                .cloned(),
        );
        v
    }

    /// Take markers from TAK devices, if the operator wants them.
    pub fn receive(&mut self, on: bool, now: f64) {
        let (incoming, uids) = (&mut self.incoming, &self.uids);
        incoming.poll(on, now, |u| uids.iter().any(|x| x == u));
    }

    /// Only the markers from TAK devices.
    pub fn received(&self) -> impl Iterator<Item = &Mark> {
        self.incoming.marks()
    }

    /// One line for the operator about receiving; empty when off.
    pub fn receive_status(&self) -> String {
        self.incoming.status()
    }

    fn learn(&mut self, call: &str, grid: &str, mode: &'static str, t: f64) {
        let grid = grid.to_ascii_uppercase();
        let Some(place) = maidenhead(&grid).filter(|_| is_call(call)) else {
            return;
        };
        // "FM16" in a heartbeat doesn't undo "GRID FM16DV"
        if self.heard.get(call).is_some_and(|s| {
            s.grid.len() > grid.len() && s.grid.starts_with(&grid) && t - s.t < DAY_S
        }) {
            return;
        }
        let s = Station {
            grid,
            place,
            t,
            mode,
        };
        for r in &mut self.reports {
            if r.from == call && r.place.is_none() {
                r.place = Some(station_place(&s));
            }
        }
        self.heard.insert(call.to_string(), s);
    }

    /// A message from `from`: a report, or a "GRID FM16DV".
    fn message(&mut self, from: &str, text: &str, mode: &'static str, t: f64) {
        let from = from.trim().to_ascii_uppercase();
        self.note_call(&from, mode, t);
        let words: Vec<&str> = text.split_whitespace().collect();
        if let Some(w) = words.windows(2).find(|w| w[0].eq_ignore_ascii_case("GRID")) {
            self.learn(&from, w[1], mode, t);
        }
        let Some(report) = report::parse(text).filter(|r| r.kind.has_location()) else {
            return;
        };
        let given = report.get("L").and_then(|l| {
            let p = parse_location(l)?;
            let how = format!("Position as sent: {l} ({})", precision_text(p.ce_m));
            Some((p, how))
        });
        let place = given.or_else(|| self.heard.get(&from).map(station_place));
        let e = Entry {
            from,
            report,
            t,
            mode,
            place,
        };
        let id = e.uid();
        self.reports.retain(|r| r.uid() != id);
        self.reports.push(e);
        if self.reports.len() > KEEP {
            self.reports.drain(..KEEP / 10);
        }
    }

    /// An FT8 or FT4 decode: "CQ K1ABC FN42", "W1AW K1ABC FN42".
    pub fn on_ftx(&mut self, h: &Heard) {
        let w: Vec<&str> = h.text.split_whitespace().collect();
        let sender = match w[..] {
            ["CQ", ..] => w[1..].iter().find(|x| is_call(x)).copied(),
            [_, from, ..] => Some(from),
            _ => None,
        };
        if let Some(c) = sender {
            self.note_call(c, h.mode.name(), h.t);
        }
        if let [.., call, grid] = w[..] {
            if w.len() >= 3 && is_grid(grid) {
                self.learn(call, grid, h.mode.name(), h.t);
            }
        }
    }

    /// A complete JS8 message.
    pub fn on_js8(&mut self, m: &Js8Msg) {
        if !m.ok {
            return;
        }
        let from = m.from.trim();
        self.note_call(from, "JS8", m.t);
        if m.heartbeat || m.cq {
            if let Some(g) = m.text.split_whitespace().find(|w| is_grid(w)) {
                self.learn(from, g, "JS8", m.t);
            }
        } else if m.cmd == " GRID" {
            self.learn(
                from,
                m.text.split_whitespace().next().unwrap_or(""),
                "JS8",
                m.t,
            );
        } else {
            self.message(from, &m.text, "JS8", m.t);
        }
    }

    /// Something the Dispatch station heard.
    pub fn on_dispatch(&mut self, t: f64, e: &crate::station::Event) {
        use crate::station::Event as S;
        const MODE: &str = "DISPATCH";
        match e {
            S::HeardShort { desc, .. } => {
                let from = desc.split_whitespace().nth(1).unwrap_or("");
                self.note_call(from, MODE, t);
            }
            S::Message { from, text } => self.message(from, text, MODE, t),
            S::HeardData {
                from,
                to,
                part,
                more,
                text,
                ..
            } => {
                self.note_call(from, MODE, t);
                let at = self
                    .chains
                    .iter()
                    .position(|c| c.from == *from && c.to == *to);
                let mut c = match (part, at) {
                    (0, i) => {
                        if let Some(i) = i {
                            self.chains.remove(i);
                        }
                        Chain {
                            from: from.clone(),
                            to: to.clone(),
                            next: 0,
                            text: String::new(),
                        }
                    }
                    (_, Some(i)) => self.chains.remove(i),
                    (_, None) => return,
                };
                if *part > c.next {
                    return; // a part was missed: don't guess
                }
                if *part == c.next {
                    c.text.push_str(text);
                    c.next += 1;
                    if !more {
                        self.message(from, &c.text, MODE, t);
                        return;
                    }
                }
                // keep waiting (a repeated part changes nothing)
                self.chains.push(c);
                if self.chains.len() > 50 {
                    self.chains.remove(0);
                }
            }
            _ => {}
        }
    }

    fn points(&self, s: &TakSettings) -> Vec<Point> {
        let mut v: Vec<Point> = self
            .reports
            .iter()
            .filter(|r| r.t > self.since)
            .filter_map(Entry::point)
            .collect();
        if s.stations {
            let recent = self.heard.iter().filter(|(_, h)| h.t > self.since);
            v.extend(recent.map(|(call, h)| Point {
                uid: uid(&["station", call]),
                name: format!("{call} ({})", h.mode),
                place: h.place,
                t: h.t,
                argb: WHITE,
                remarks: format!("Station {call}. {}", station_place(h).1),
            }));
        }
        v
    }

    /// Send markers that are new, changed or due again. Cheap when there are none.
    pub fn sync(&mut self, s: &TakSettings, now: f64) {
        if !s.on {
            return;
        }
        let keep = s.hours * 3600.0;
        let failed = {
            let mut g = self.net.lock().unwrap();
            let again = g.error.as_ref().is_some_and(|e| now - e.1 > RETRY_S);
            if again {
                g.error = None;
            }
            again
        };
        if failed || self.addr != s.addr {
            self.sent.clear();
            self.addr = s.addr.clone();
        }
        let mut due = self.points(s);
        due.retain(|p| {
            now - p.t < keep
                && self
                    .sent
                    .get(&p.uid)
                    .is_none_or(|(q, t)| q != p || now - t >= RESEND_S)
        });
        if due.is_empty() {
            return;
        }
        self.remember(&due);
        let events = due.iter().map(|p| event_xml(p, now, p.t + keep)).collect();
        self.sent.retain(|_, (p, _)| now - p.t < keep);
        for p in due {
            self.sent.insert(p.uid.clone(), (p, now));
        }
        self.post(&s.addr, events);
    }

    fn remember(&mut self, points: &[Point]) {
        let mut new = String::new();
        for p in points {
            // a marker sent since this program started is already on the list
            if !self.sent.contains_key(&p.uid) && !self.uids.contains(&p.uid) {
                self.uids.push(p.uid.clone());
                new += &format!("{}\n", p.uid);
            }
        }
        let extra = self.uids.len().saturating_sub(KEEP_UIDS);
        self.uids.drain(..extra);
        let Some(f) = self.file.as_ref().filter(|_| !new.is_empty()) else {
            return;
        };
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(f)
            .and_then(|mut f| f.write_all(new.as_bytes()));
    }

    fn post(&mut self, addr: &str, events: Vec<String>) {
        // sending is on its own thread: looking up a host name can take seconds
        let net = self.net.clone();
        let tx = self.tx.get_or_insert_with(|| {
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || sender(rx, net));
            tx
        });
        let _ = tx.send(Job {
            addr: addr.to_string(),
            events,
        });
    }

    /// Send a marker at `grid` that goes stale after 5 minutes, to check the connection.
    pub fn test(&mut self, s: &TakSettings, grid: &str, now: f64) -> Result<(), String> {
        let place = maidenhead(grid).ok_or("set your grid first: the test marker goes there")?;
        let p = Point {
            uid: uid(&["test"]),
            name: "Dispatch test".into(),
            place,
            t: now,
            argb: CYAN,
            remarks: "Test marker from Dispatch: TAK is receiving. Stale after 5 minutes.".into(),
        };
        self.remember(std::slice::from_ref(&p));
        self.post(&s.addr, vec![event_xml(&p, now, now + 300.0)]);
        Ok(())
    }

    /// Take every marker we sent off the TAK maps. Returns how many.
    pub fn remove_all(&mut self, s: &TakSettings, now: f64) -> usize {
        let uids = std::mem::take(&mut self.uids);
        self.sent.clear();
        self.since = now;
        if let Some(f) = &self.file {
            let _ = std::fs::remove_file(f);
        }
        if !uids.is_empty() {
            self.post(&s.addr, uids.iter().map(|u| delete_xml(u, now)).collect());
        }
        uids.len()
    }

    /// One line for the operator.
    pub fn status(&self) -> String {
        let g = self.net.lock().unwrap();
        if let Some((e, _)) = &g.error {
            return e.clone();
        }
        let waiting = self.reports.iter().filter(|r| r.place.is_none()).count();
        let mut s = format!("{} events sent", g.sent);
        if waiting > 0 {
            s += &format!("; {waiting} report(s) with no known location");
        }
        s
    }
}

fn station_place(s: &Station) -> (Place, String) {
    let (d, h) = utc_text(s.t);
    let how = format!(
        "Position is the centre of grid {} ({}), which the station gave on {} {d} {}Z; not its \
         exact position.",
        s.grid,
        precision_text(s.place.ce_m),
        s.mode,
        &h[..5]
    );
    (s.place, how)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::op::Mode;
    use crate::station::Event as S;
    use std::time::Duration;

    const NOW: f64 = 1_794_960_000.0; // 2026-11-18 00:00 UTC

    fn cfg(addr: &str) -> TakSettings {
        TakSettings {
            on: true,
            addr: addr.into(),
            stations: false,
            hours: 24.0,
        }
    }

    fn points(t: &Tak) -> Vec<Point> {
        t.points(&cfg(""))
    }

    fn data(part: u8, more: bool, text: &str) -> S {
        S::HeardData {
            from: "K1ABC".into(),
            to: None,
            part,
            more,
            text: text.into(),
            snr_db: -10.0,
        }
    }

    fn ft8(text: &str) -> Heard {
        Heard {
            t: NOW,
            mode: Mode::Ft8,
            snr_db: -5.0,
            dt_s: 0.0,
            freq_hz: 1200.0,
            text: text.into(),
            itype: 0,
        }
    }

    #[test]
    fn a_report_goes_where_it_says() {
        let mut t = Tak::default();
        t.on_dispatch(
            NOW,
            &data(0, false, "#CHECKIN S:NEED L:EM83KX N:WATER <4> & FUEL"),
        );
        // the repeat of a bulletin is the same marker
        t.on_dispatch(
            NOW + 30.0,
            &data(0, false, "#CHECKIN S:NEED L:EM83KX N:WATER <4> & FUEL"),
        );
        let p = points(&t);
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].name, "CHECKIN K1ABC (NEED) (DISPATCH)");
        assert_eq!(p[0].argb, YELLOW);
        let x = event_xml(&p[0], NOW, NOW + 60.0);
        assert!(x.contains("time=\"2026-11-18T00:00:00.000Z\""), "{x}");
        assert!(x.contains("stale=\"2026-11-18T00:01:00.000Z\""), "{x}");
        assert!(x.contains("WATER &lt;4&gt; &amp; FUEL"), "{x}");
        assert!(x.contains("lat=\"33.97"), "{x}");
    }

    #[test]
    fn without_a_location_the_senders_grid_is_used() {
        let mut t = Tak::default();
        t.on_dispatch(NOW, &data(0, false, "#SITREP S:RED N:ROAD OUT"));
        assert!(points(&t).is_empty());
        assert!(t.status().contains("1 report(s) with no known location"));
        t.on_ftx(&ft8("W1AW K1ABC RR73"));
        t.on_ftx(&ft8("K1ABC W1AW FN31"));
        assert!(points(&t).is_empty());
        t.on_ftx(&ft8("CQ POTA K1ABC FM16"));
        let p = points(&t);
        assert_eq!((p[0].place.at.lat, p[0].place.at.lon), (36.5, -77.0));
        assert!(p[0].remarks.contains("grid FM16"), "{}", p[0].remarks);
        // a finer grid serves later reports and isn't undone by a coarser one
        t.on_dispatch(NOW, &data(0, false, "GRID FM16DV"));
        t.on_ftx(&ft8("CQ K1ABC FM16"));
        t.on_dispatch(NOW, &data(0, false, "#POSREP S:HOLDING"));
        assert!(points(&t)[1].remarks.contains("grid FM16DV"));
    }

    #[test]
    fn marks_for_our_own_map() {
        let mut t = Tak::default();
        t.on_dispatch(NOW, &data(0, false, "#SITREP S:RED L:EM83"));
        t.on_ftx(&ft8("CQ K1ABC FN42"));
        t.on_ftx(&ft8("K1ABC W1AW -05")); // no grid: its licence address
        t.on_ftx(&ft8("K1ABC W1AW/P R-05")); // away from it: nowhere
        t.on_ftx(&ft8("CQ DL1ABC")); // not a US call
        let mut m = t.marks(24.0, NOW + 60.0);
        m.sort_by_key(|m| m.kind);
        let got: Vec<_> = m.iter().map(|m| (m.kind, m.call.as_str())).collect();
        assert_eq!(
            got,
            [
                (MarkKind::Licence, "W1AW"),
                (MarkKind::Station, "K1ABC"),
                (MarkKind::Report, "K1ABC")
            ]
        );
        assert_eq!(m[2].rgb, [255, 0, 0]);
        // a licence address never goes to TAK
        let mut s = cfg("");
        s.stations = true;
        assert_eq!(t.points(&s).len(), 2);
        // removing markers from TAK leaves our map alone; time does not
        t.remove_all(&s, NOW + 60.0);
        assert!(t.points(&s).is_empty());
        assert_eq!(t.marks(24.0, NOW + 60.0).len(), 3);
        t.prune(1.0, NOW + 7200.0);
        assert!(t.reports.is_empty() && t.calls.is_empty() && !t.heard.is_empty());
    }

    #[test]
    fn chained_parts_are_joined() {
        let mut t = Tak::default();
        for (p, m, s) in [
            (0, true, "#SPOT S:2 A:TREE"),
            (0, true, "#SPOT S:2 A:TREE"),
            (1, false, " DOWN L:FM16"),
            (1, false, " DOWN L:FM16"),
        ] {
            t.on_dispatch(NOW, &data(p, m, s));
        }
        let p = points(&t);
        assert_eq!(p.len(), 1);
        assert!(p[0].remarks.contains("Activity: TREE DOWN"));
        // part 1 missed
        let mut t = Tak::default();
        t.on_dispatch(NOW, &data(0, true, "#SPOT S:2 L:FM16"));
        t.on_dispatch(NOW, &data(2, false, " X"));
        assert!(points(&t).is_empty() && t.chains.is_empty());
    }

    #[test]
    fn js8_reports_and_grids() {
        use dispatch_modes::js8::message::{build, unpack};
        let hear = |t: &mut Tak, text: &str| {
            let mut a = crate::js8msg::Assembler::new();
            for (i, (f, ty)) in build("K1ABC", &crate::op::grid4("FM16DV"), text)
                .unwrap()
                .iter()
                .enumerate()
            {
                let mut h = ft8(&unpack(f, *ty).unwrap());
                h.mode = Mode::Js8;
                h.itype = *ty;
                h.t += 15.0 * i as f64;
                if let Some(m) = a.push(&h) {
                    t.on_js8(&m);
                }
            }
        };
        for (text, grid) in [
            ("HB", "FM16"),
            ("CQ CQ CQ", "FM16"),
            ("KQ4TGD GRID FM16DV", "FM16DV"),
        ] {
            let mut t = Tak::default();
            hear(&mut t, text);
            assert_eq!(t.heard["K1ABC"].grid, grid, "{text}");
        }
        for text in [
            "#CHECKIN S:GOOD L:EM83KX N:ALL OK",
            "@TEAM #CHECKIN S:GOOD L:EM83KX N:ALL OK",
            "KQ4TGD MSG #CHECKIN S:GOOD L:EM83KX N:ALL OK",
        ] {
            let mut t = Tak::default();
            hear(&mut t, text);
            let p = points(&t);
            assert_eq!(p.len(), 1, "{text}");
            assert_eq!(p[0].argb, GREEN);
            assert!(p[0].remarks.contains("Note: ALL OK"), "{}", p[0].remarks);
        }
    }

    #[test]
    fn sent_once_resent_and_removed() {
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        rx.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let recv = || {
            let mut b = [0; 4096];
            let n = rx.recv(&mut b).expect("an event");
            String::from_utf8(b[..n].to_vec()).unwrap()
        };
        let file = std::env::temp_dir().join(format!("dispatch-tak-{}", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let mut s = cfg(&rx.local_addr().unwrap().to_string());
        let mut t = Tak::new(Some(file.clone()));
        t.on_dispatch(NOW, &data(0, false, "#POSREP L:FM16"));
        s.on = false;
        t.sync(&s, NOW);
        assert!(t.sent.is_empty(), "off means off");
        s.on = true;
        t.sync(&s, NOW + 1.0);
        t.sync(&s, NOW + 2.0); // nothing new
        t.sync(&s, NOW + 700.0); // due again
        assert!(recv().contains("time=\"2026-11-18T00:00:01.000Z\""));
        assert!(recv().contains("time=\"2026-11-18T00:11:40.000Z\""));
        // a new run still knows what to remove
        let mut t = Tak::new(Some(file.clone()));
        assert_eq!(t.remove_all(&s, NOW + 800.0), 1);
        let x = recv();
        assert!(x.contains("t-x-d-d") && x.contains("<link uid=\"Dispatch.K1ABC.POSREP."));
        assert!(!file.exists());
        t.test(&s, "FM16", NOW).unwrap();
        assert!(recv().contains("Dispatch test"));
        assert!(t.test(&s, "", NOW).is_err());
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn stale_reports_and_removed_stations_are_not_sent() {
        let mut t = Tak::default();
        t.on_dispatch(NOW, &data(0, false, "#POSREP L:FM16"));
        t.on_ftx(&ft8("CQ W1AW FN31"));
        let mut s = cfg("127.0.0.1:9");
        s.stations = true;
        assert_eq!(t.points(&s).len(), 2);
        t.remove_all(&s, NOW + 1.0);
        assert!(t.points(&s).is_empty());
        t.on_dispatch(NOW, &data(0, false, "#POSREP L:FM16"));
        t.sync(&s, NOW + 25.0 * 3600.0);
        assert!(t.sent.is_empty());
    }
}
