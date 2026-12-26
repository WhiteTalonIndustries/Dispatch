// SPDX-License-Identifier: GPL-3.0-or-later
//! Temporary Flight Restrictions on the map, from the FAA's public site (tfr.faa.gov). Off until
//! the operator turns it on; then the list is asked for every 10 minutes. The last files received
//! are kept in ~/.dispatch/tfr, so they are still there without a network.
//!
//! The rules for updating follow TFR-TAK (S2 Underground, used with permission): a failed or
//! doubtful answer never removes anything from the map. So do the alerts: one for each TFR that is
//! new in the list and near the operator. There is no sound, which could go out over the radio.

use crate::layers::{fetch, json_field};
use dispatch_app::geo::{distance_bearing, LatLon, Place};
use dispatch_app::session::{utc, utc_text};
use dispatch_app::tak::{Mark, MarkKind};
use dispatch_app::tfr::{self, notam_id, Category, State, Tfr};
use eframe::egui::{self, Color32, RichText};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

const LIST: &str = "https://tfr.faa.gov/tfrapi/exportTfrList";
const DETAIL: &str = "https://tfr.faa.gov/download/detail_";
const MIN: i64 = 60_000;
const POLL: i64 = 10 * MIN;
/// Read each TFR again at least this often: they are amended.
const AGAIN: i64 = 60 * MIN;
/// Most TFRs read again in one go; new ones are not limited.
const AGAIN_MOST: usize = 15;
/// Older than this, the list is marked as old.
const STALE: i64 = 30 * MIN;
const WARN: Color32 = Color32::from_rgb(255, 150, 60);

#[derive(Clone, Debug, PartialEq)]
struct Entry {
    id: String,
    kind: String,
    about: String,
    created: String,
}

/// The FAA's list. Anything that isn't plainly a list is refused, so that an error page can't
/// look like "no TFRs". Also how many rows couldn't be read.
fn parse_list(json: &[u8]) -> Result<(Vec<Entry>, usize), String> {
    let s = std::str::from_utf8(json).map_err(|_| "not text")?;
    let s = s.trim_start_matches('\u{feff}').trim();
    let rows = s.strip_prefix('[').and_then(|s| s.strip_suffix(']'));
    let rows = rows.ok_or("not a list")?.trim();
    let (mut v, mut bad) = (Vec::<Entry>::new(), 0);
    for r in rows.split('{').skip(1) {
        let get = |k| json_field(r, k).unwrap_or_default().trim().to_string();
        let id = get("notam_id");
        if notam_id(&id).is_none() {
            bad += 1;
        } else if v.iter().all(|e| e.id != id) {
            v.push(Entry {
                id,
                kind: get("type"),
                about: get("description"),
                created: get("creation_date"),
            });
        }
    }
    if (v.is_empty() && !rows.is_empty()) || bad > v.len() {
        return Err("most of its rows are unreadable".into());
    }
    Ok((v, bad))
}

#[derive(Clone)]
struct Item {
    entry: Entry,
    tfr: Option<Arc<Tfr>>,
    /// Why its details couldn't be read.
    error: String,
    /// When its details were read, and from which row of the list.
    read: i64,
    from: Option<Entry>,
    /// Gone from the latest list: perhaps cancelled. Dropped if gone from the next one too.
    missing: bool,
}

/// What we hold, and when it is from.
#[derive(Clone, Default)]
struct Feed {
    items: Vec<Item>,
    /// When the FAA's list was last accepted.
    listed: Option<i64>,
    problem: String,
    /// When a sudden drop in the number of TFRs was first seen.
    dropped: Option<i64>,
    busy: bool,
}

impl Feed {
    /// Take a new list, unless it looks wrong. Returns the TFRs that are gone for good.
    fn accept(&mut self, list: Vec<Entry>, bad: usize, now: i64) -> Result<Vec<String>, String> {
        let had = self.items.iter().filter(|i| !i.missing).count();
        if list.is_empty() && had >= 3 {
            // some nationwide notices are always listed
            return Err(format!(
                "The FAA's list came back empty. Keeping the last {had}."
            ));
        }
        if had >= 10 && list.len() * 2 < had {
            let since = *self.dropped.get_or_insert(now);
            if now - since < 30 * MIN {
                return Err(format!(
                    "The FAA's list dropped from {had} to {}. Keeping the last one until that is \
                     confirmed.",
                    list.len()
                ));
            }
        }
        self.dropped = None;
        self.listed = Some(now);
        self.problem = match bad {
            0 => String::new(),
            n => format!("{n} rows of the FAA's list are unreadable."),
        };
        let mut gone = Vec::new();
        self.items.retain_mut(|i| {
            let listed = list.iter().any(|e| e.id == i.entry.id);
            let drop = !listed && i.missing;
            i.missing = !listed;
            if drop {
                gone.push(i.entry.id.clone());
            }
            !drop
        });
        for e in list {
            match self.items.iter_mut().find(|i| i.entry.id == e.id) {
                Some(i) => i.entry = e,
                None => self.items.push(Item {
                    entry: e,
                    tfr: None,
                    error: String::new(),
                    read: 0,
                    from: None,
                    missing: false,
                }),
            }
        }
        Ok(gone)
    }

    /// The TFRs whose details to read now.
    fn wanted(&self, now: i64) -> Vec<String> {
        let here = || self.items.iter().filter(|i| !i.missing);
        let new =
            |i: &&Item| i.tfr.is_none() || !i.error.is_empty() || i.from.as_ref() != Some(&i.entry);
        let mut old: Vec<&Item> = here().filter(|i| !new(i) && now - i.read > AGAIN).collect();
        old.sort_by_key(|i| i.read);
        old.truncate(AGAIN_MOST);
        let v = here().filter(new).chain(old);
        v.map(|i| i.entry.id.clone()).collect()
    }

    /// Take a detail file. What we had stays if it can't be read.
    fn detail(&mut self, id: &str, data: Result<&[u8], String>, now: i64) -> bool {
        let Some(i) = self.items.iter_mut().find(|i| i.entry.id == id) else {
            return false;
        };
        match data.and_then(|d| tfr::parse(d, id, &i.entry.kind)) {
            Ok(t) => {
                i.tfr = Some(Arc::new(t));
                i.error.clear();
                i.read = now;
                i.from = Some(i.entry.clone());
                true
            }
            Err(e) => {
                i.error = format!("The FAA's details couldn't be read: {e}");
                false
            }
        }
    }

    /// What was kept from last time.
    fn load(dir: &Path) -> Feed {
        let mut f = Feed::default();
        let list = dir.join("list.json");
        let ms = |p: &Path| {
            let t = std::fs::metadata(p).ok()?.modified().ok()?;
            Some(t.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as i64)
        };
        let Some(when) = ms(&list) else { return f };
        let Some((v, bad)) = std::fs::read(&list).ok().and_then(|d| parse_list(&d).ok()) else {
            return f;
        };
        let _ = f.accept(v.clone(), bad, when);
        for e in &v {
            let p = dir.join(file_name(&e.id));
            if let Ok(d) = std::fs::read(&p) {
                f.detail(&e.id, Ok(&d), ms(&p).unwrap_or(0));
            }
        }
        f
    }
}

/// Made from the two numbers only: nothing else from the network gets into a path or address.
fn file_name(id: &str) -> String {
    let (y, n) = notam_id(id).unwrap_or_default();
    format!("detail_{y}_{n:04}.xml")
}

fn save(dir: &Path, name: &str, data: &[u8]) {
    let part = dir.join(format!("{name}.part"));
    let _ = std::fs::create_dir_all(dir)
        .and_then(|_| std::fs::write(&part, data))
        .and_then(|_| std::fs::rename(&part, dir.join(name)));
}

fn now_ms() -> i64 {
    (utc() * 1000.0) as i64
}

/// Ask the FAA now and then, until `on` is cleared.
fn run(mut f: Feed, dir: &Path, on: &AtomicBool, again: &AtomicBool, tx: &mpsc::Sender<Feed>) {
    let going = || on.load(Ordering::Relaxed);
    let mut due = f.listed.map_or(0, |t| t + 2 * MIN);
    let mut failures = 0;
    while going() {
        if now_ms() < due && !again.swap(false, Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(500));
            continue;
        }
        again.store(false, Ordering::Relaxed);
        f.busy = true;
        let _ = tx.send(f.clone());
        let ok = poll(&mut f, dir, &going, tx);
        f.busy = false;
        failures = if ok { 0 } else { failures + 1 };
        due = now_ms()
            + match failures {
                0 if f.items.iter().all(|i| i.error.is_empty()) => POLL,
                0 | 2 => 2 * MIN,
                1 => MIN,
                _ => 5 * MIN,
            };
        if tx.send(f.clone()).is_err() {
            return;
        }
    }
}

fn poll(f: &mut Feed, dir: &Path, going: &impl Fn() -> bool, tx: &mpsc::Sender<Feed>) -> bool {
    let raw = match fetch(LIST, 8_000_000, false) {
        Ok(d) => d,
        Err(e) => {
            f.problem = format!("Can't get the FAA's list: {e}");
            return false;
        }
    };
    if !going() {
        return true;
    }
    let taken = parse_list(&raw)
        .map_err(|e| format!("The FAA's list can't be read: {e}."))
        .and_then(|(v, bad)| f.accept(v, bad, now_ms()));
    match taken {
        Ok(gone) => {
            save(dir, "list.json", &raw);
            for id in gone {
                let _ = std::fs::remove_file(dir.join(file_name(&id)));
            }
        }
        Err(e) => {
            f.problem = e;
            return false;
        }
    }
    for (n, id) in f.wanted(now_ms()).iter().enumerate() {
        if !going() {
            return true;
        }
        if n % 10 == 0 {
            let _ = tx.send(f.clone());
        }
        std::thread::sleep(Duration::from_millis(250)); // easy on their server
        let name = file_name(id);
        let url = format!("{DETAIL}{}", &name["detail_".len()..]);
        let d = fetch(&url, tfr::MAX_FILE as u64, false);
        if f.detail(id, d.as_deref().map_err(Clone::clone), now_ms()) {
            save(dir, &name, &d.unwrap_or_default());
        }
    }
    true
}

/// "Nov 2 14:15Z"
fn when(ms: i64) -> String {
    let (d, t) = utc_text(ms as f64 / 1000.0);
    const M: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let n = |r: std::ops::Range<usize>| d[r].parse::<usize>().unwrap_or(1);
    let month = M[n(5..7).clamp(1, 12) - 1];
    let year = match d[..4] == utc_text(utc()).0[..4] {
        true => String::new(),
        false => format!(" {}", &d[..4]),
    };
    format!("{month} {}{year} {}Z", n(8..10), &t[..5])
}

fn status(t: &Tfr, now: i64) -> String {
    let next = t.next_change(now);
    match (t.state(now), next) {
        (State::Active, Some(e)) => format!("active until {}", when(e)),
        (State::Active, None) => "active, no end given".into(),
        (State::Pending, Some(s)) => format!("starts {}", when(s)),
        (State::Between, Some(s)) => format!("not now; next {}", when(s)),
        _ => "ended".into(),
    }
}

/// A TFR as shown: in the window's list, and on the map if it has an outline.
struct Row {
    id: String,
    title: String,
    status: String,
    state: Option<State>,
    category: Category,
    /// Kilometres to its edge; 0 inside.
    km: Option<f64>,
    text: String,
    mark: Option<Mark>,
}

impl Row {
    /// "VIP 6/4199  Rome, NEW YORK, active until Nov 2 18:15Z, 43 km away"
    fn headline(&self) -> String {
        let far = match self.km {
            Some(0.0) => "you are inside it".into(),
            Some(km) => format!("{km:.0} km away"),
            None => "no outline: read its text to see where".into(),
        };
        format!("{}, {}, {far}", self.title, self.status)
    }
}

fn row(i: &Item, now: i64, home: Option<LatLon>) -> Row {
    let maybe = if i.missing { ", perhaps cancelled" } else { "" };
    let Some(t) = &i.tfr else {
        let error = match i.error.as_str() {
            "" => "Details not read yet",
            e => e,
        };
        return Row {
            id: i.entry.id.clone(),
            title: format!("{} {}", i.entry.kind, i.entry.id),
            status: format!("times not known{maybe}"),
            state: None,
            category: Category::of("", &i.entry.kind),
            km: None,
            text: format!("{}\n{error}", i.entry.about),
            mark: None,
        };
    };
    let state = t.state(now);
    let status = status(t, now) + maybe;
    let title = format!("{} {}", t.category.label(), t.id);
    let mut text = format!("TFR, FAA: {status}\n{}\n", t.place);
    for a in &t.areas {
        let name = if a.name.is_empty() { "Area" } else { &a.name };
        text += &format!("{name}: {} to {}", a.floor, a.ceiling);
        if t.areas.len() > 1 && state == State::Active {
            text += match a.schedule.state(now) {
                State::Active => ", active",
                _ => ", not active now",
            };
        }
        if !a.note.is_empty() {
            text += &format!(". {}", a.note);
        }
        text.push('\n');
    }
    for w in &t.warnings {
        text += &format!("Check: {w}\n");
    }
    if !i.error.is_empty() {
        text += &format!("{}. This is the version read before.\n", i.error);
    }
    text += "For awareness only, not for flight planning. The NOTAM is the authority:\n\n";
    text += &t.text;

    let lines: Vec<Vec<LatLon>> = t
        .areas
        .iter()
        .filter(|a| !a.outline.is_empty())
        .map(|a| a.outline.iter().chain(a.outline.first()).copied().collect())
        .collect();
    let km = home.and_then(|h| {
        let edge = lines.iter().flatten().map(|p| distance_bearing(h, *p).0);
        let edge = edge.min_by(f64::total_cmp)?;
        Some(if lines.iter().any(|l| inside(l, h)) {
            0.0
        } else {
            edge
        })
    });
    let mark = lines.first().filter(|_| state != State::Ended).map(|l| {
        let mut rgb = t.category.rgb();
        if state != State::Active {
            rgb = rgb.map(|c| (c as u16 / 2 + 45) as u8);
        }
        Mark {
            uid: format!("tfr|{}", t.id),
            kind: MarkKind::Tfr,
            call: format!("{title}, {status}"),
            place: Place {
                at: middle(l),
                ce_m: 0.0,
            },
            t: now as f64 / 1000.0,
            rgb,
            text: text.clone(),
            lines: Arc::new(lines.clone()),
        }
    });
    Row {
        id: t.id.clone(),
        title: format!("{title}  {}", t.place),
        status,
        state: Some(state),
        category: t.category,
        km,
        text,
        mark,
    }
}

/// East-west degrees from one longitude to another, the short way.
fn east(from: f64, to: f64) -> f64 {
    (to - from + 180.0).rem_euclid(360.0) - 180.0
}

fn middle(l: &[LatLon]) -> LatLon {
    let first = l[0];
    let (mut a, mut b) = ((first.lat, 0.0f64), (first.lat, 0.0f64));
    for p in l {
        let x = east(first.lon, p.lon);
        a = (a.0.min(p.lat), a.1.min(x));
        b = (b.0.max(p.lat), b.1.max(x));
    }
    LatLon {
        lat: (a.0 + b.0) / 2.0,
        lon: east(0.0, first.lon + (a.1 + b.1) / 2.0),
    }
}

/// Is p inside a closed line?
fn inside(l: &[LatLon], p: LatLon) -> bool {
    let crossings = l.windows(2).filter(|w| {
        let (a, b) = (w[0], w[1]);
        let (ax, bx) = (east(p.lon, a.lon), east(p.lon, b.lon));
        (a.lat > p.lat) != (b.lat > p.lat)
            && ax + (p.lat - a.lat) / (b.lat - a.lat) * (bx - ax) > 0.0
    });
    crossings.count() % 2 == 1
}

pub struct Tfrs {
    dir: PathBuf,
    /// Cleared to stop the thread; None while off.
    on: Option<Arc<AtomicBool>>,
    again: Arc<AtomicBool>,
    rx: Option<mpsc::Receiver<Feed>>,
    feed: Feed,
    rows: Vec<Row>,
    /// When and from where the rows were made.
    made: Option<(i64, Option<LatLon>)>,
    security: bool,
    pub open: bool,
    /// Alert for new ones within this many km; None for no alerts.
    near: Option<f64>,
    /// TFRs that need no alert (any more). None until there has been a list: those in the first
    /// one are not news.
    seen: Option<HashSet<String>>,
    /// New ones near the operator that haven't been dismissed.
    alerts: Vec<String>,
}

/// Alert distance to begin with, km (about 50 nautical miles).
const NEAR: f64 = 100.0;

/// Is a TFR near enough to say so? With no outline there is no telling, so yes.
fn is_near(r: &Row, home: Place, near: f64) -> bool {
    // the operator may be anywhere in their grid square
    let km = r.km.map(|km| km - home.ce_m / 1000.0);
    !matches!(r.state, None | Some(State::Ended)) && km.is_none_or(|km| km <= near)
}

impl Tfrs {
    pub fn new(dir: PathBuf) -> Tfrs {
        let was_on = dir.join("on").exists();
        let read = |f: &str| std::fs::read_to_string(dir.join(f)).ok();
        let near = match read("alerts") {
            Some(s) => s
                .trim()
                .parse()
                .ok()
                .filter(|k| (10.0..=2000.0).contains(k)),
            None => Some(NEAR),
        };
        let seen = read("seen").map(|s| s.lines().map(String::from).collect());
        let mut t = Tfrs {
            dir,
            on: None,
            again: Arc::default(),
            rx: None,
            feed: Feed::default(),
            rows: Vec::new(),
            made: None,
            security: false,
            open: false,
            near,
            seen,
            alerts: Vec::new(),
        };
        if was_on {
            t.start();
        }
        t
    }

    fn start(&mut self) {
        let on = Arc::new(AtomicBool::new(true));
        let (tx, rx) = mpsc::channel();
        let (dir, going, again) = (self.dir.clone(), on.clone(), self.again.clone());
        std::thread::spawn(move || {
            let f = Feed::load(&dir);
            let _ = tx.send(f.clone());
            run(f, &dir, &going, &again, &tx);
        });
        self.on = Some(on);
        self.rx = Some(rx);
    }

    fn switch(&mut self, on: bool) {
        let flag = self.dir.join("on");
        if on {
            let _ = std::fs::create_dir_all(&self.dir).and_then(|_| std::fs::write(flag, ""));
            self.start();
        } else {
            let _ = std::fs::remove_file(flag);
            self.stop();
            self.rx = None;
            self.feed = Feed::default();
            self.alerts.clear();
        }
        self.made = None;
    }

    fn save_seen(&self) {
        if let Some(seen) = &self.seen {
            let v: Vec<&str> = seen.iter().map(String::as_str).collect();
            save(&self.dir, "seen", v.join("\n").as_bytes());
        }
    }

    /// Find new TFRs near the operator. Returns what to say about those just found.
    fn news(&mut self, home: Option<Place>) -> Vec<String> {
        if self.feed.listed.is_none() {
            return Vec::new();
        }
        let listed: HashSet<&String> = self.rows.iter().map(|r| &r.id).collect();
        self.alerts.retain(|id| listed.contains(id));
        let Some(seen) = &mut self.seen else {
            self.seen = Some(listed.into_iter().cloned().collect());
            self.save_seen();
            return Vec::new();
        };
        let had = seen.len();
        seen.retain(|id| listed.contains(id));
        let mut changed = seen.len() != had;
        let mut say = Vec::new();
        for r in &self.rows {
            // without its details, or our place, it can't be judged yet
            let (Some(home), Some(_)) = (home, r.state) else {
                continue;
            };
            if seen.contains(&r.id) || self.alerts.contains(&r.id) {
                continue;
            }
            // one that is dismissed counts as seen; until then it comes back after a restart
            if self.near.is_some_and(|n| is_near(r, home, n)) {
                self.alerts.push(r.id.clone());
                say.push(format!("New flight restriction: {}", r.headline()));
            } else {
                changed |= seen.insert(r.id.clone());
            }
        }
        if changed {
            self.save_seen();
        }
        say
    }

    fn dismiss(&mut self, id: &str) {
        self.alerts.retain(|a| a != id);
        if let Some(seen) = &mut self.seen {
            seen.insert(id.into());
            self.save_seen();
        }
    }

    pub fn has_alerts(&self) -> bool {
        !self.alerts.is_empty()
    }

    /// The alerts, one line each. Returns the id of one to show.
    pub fn banner(&mut self, ui: &mut egui::Ui) -> Option<String> {
        const MOST: usize = 4;
        let (mut show, mut gone) = (None, Vec::new());
        for id in self.alerts.iter().take(MOST) {
            let Some(r) = self.rows.iter().find(|r| r.id == *id) else {
                continue;
            };
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("New flight restriction").strong().color(WARN));
                ui.label(r.headline());
                if ui.small_button("Show").clicked() {
                    show = Some(id.clone());
                }
                if ui.small_button("Dismiss").clicked() {
                    gone.push(id.clone());
                }
            });
        }
        if self.alerts.len() > 1 {
            ui.horizontal(|ui| {
                if self.alerts.len() > MOST {
                    ui.label(format!("and {} more", self.alerts.len() - MOST));
                }
                if ui.small_button("Dismiss all").clicked() {
                    gone = self.alerts.clone();
                }
            });
        }
        for id in gone {
            self.dismiss(&id);
        }
        show
    }

    /// Open one: its mark if it has an outline, else the window with the list.
    pub fn show(&mut self, id: &str) -> Option<Mark> {
        self.security = false;
        let r = self.rows.iter().find(|r| r.id == id)?;
        self.open |= r.mark.is_none();
        r.mark.clone()
    }

    fn stop(&mut self) {
        if let Some(on) = self.on.take() {
            on.store(false, Ordering::Relaxed);
        }
    }

    /// Take news, and bring the rows up to date; call once a frame. Returns new alerts as text.
    pub fn poll(&mut self, place: Option<Place>) -> Vec<String> {
        let home = place.map(|p| p.at);
        while let Some(f) = self.rx.as_ref().and_then(|r| r.try_recv().ok()) {
            self.feed = f;
            self.made = None;
        }
        let now = now_ms();
        if self
            .made
            .is_some_and(|(t, h)| h == home && (0..20_000).contains(&(now - t)))
        {
            return Vec::new();
        }
        self.made = Some((now, home));
        self.rows = self.feed.items.iter().map(|i| row(i, now, home)).collect();
        let order = |r: &Row| match (r.state, &r.mark) {
            (Some(State::Active), Some(_)) => 0,
            (Some(State::Between), Some(_)) => 1,
            (Some(State::Pending), Some(_)) => 2,
            (Some(State::Ended), _) => 4,
            _ => 3,
        };
        let far = |r: &Row| r.km.unwrap_or(f64::MAX);
        self.rows
            .sort_by(|a, b| order(a).cmp(&order(b)).then(far(a).total_cmp(&far(b))));
        self.news(place)
    }

    /// Those with an outline that haven't ended.
    pub fn marks(&self) -> impl Iterator<Item = &Mark> {
        let rows = self.rows.iter().filter(|r| self.wanted(r));
        rows.filter_map(|r| r.mark.as_ref())
    }

    fn wanted(&self, r: &Row) -> bool {
        !self.security || matches!(r.category, Category::Security | Category::Vip)
    }

    /// The window. Returns a TFR to show on the map.
    pub fn window(&mut self, ctx: &egui::Context) -> Option<Mark> {
        let mut open = self.open;
        let mut go = None;
        egui::Window::new("Flight restrictions (TFR)")
            .open(&mut open)
            .default_size([480.0, 440.0])
            .show(ctx, |ui| go = self.contents(ui));
        self.open = open;
        go
    }

    fn contents(&mut self, ui: &mut egui::Ui) -> Option<Mark> {
        ui.horizontal_wrapped(|ui| {
            let mut on = self.on.is_some();
            if ui
                .checkbox(&mut on, "Get TFRs from the FAA")
                .on_hover_text("Asks tfr.faa.gov every 10 minutes (uses the internet)")
                .changed()
            {
                self.switch(on);
            }
            if on {
                ui.checkbox(&mut self.security, "Security and VIP only");
                if ui
                    .add_enabled(!self.feed.busy, egui::Button::new("Refresh"))
                    .clicked()
                {
                    self.again.store(true, Ordering::Relaxed);
                }
            }
        });
        if self.on.is_some() {
            ui.horizontal_wrapped(|ui| {
                let mut on = self.near.is_some();
                let mut km = self.near.unwrap_or(NEAR);
                let a = ui
                    .checkbox(&mut on, "Alert me to new ones within")
                    .on_hover_text(
                        "Of your grid. Shown at the top of the window, also with the map closed. \
                         No sound, which could go out over the radio.",
                    );
                let b = ui.add(
                    egui::DragValue::new(&mut km)
                        .range(10.0..=2000.0)
                        .speed(5.0)
                        .max_decimals(0)
                        .suffix(" km"),
                );
                ui.label(RichText::new(format!("({:.0} nm)", km / 1.852)).weak());
                if a.changed() || b.changed() {
                    self.near = (on || b.changed()).then_some(km);
                    let s = self.near.map_or("off".into(), |k| format!("{k:.0}"));
                    save(&self.dir, "alerts", s.as_bytes());
                }
            });
        }
        ui.label(
            RichText::new(
                "For awareness only, not for flight planning or navigation. The NOTAM text is \
                 the authority, and an empty map doesn't mean the airspace is open.",
            )
            .small()
            .weak(),
        );
        self.on.as_ref()?;
        let age = self.feed.listed.map(|t| now_ms() - t);
        let s = match (age, self.feed.busy) {
            (None, true) => "Asking the FAA...".into(),
            (None, _) => "Nothing received yet".into(),
            (Some(a), busy) => format!(
                "{} TFRs, list from {} min ago{}",
                self.rows.len(),
                a.max(0) / MIN,
                if busy { ", updating..." } else { "" }
            ),
        };
        if age.is_some_and(|a| a > STALE) {
            ui.colored_label(WARN, format!("OLD: {s}"));
        } else {
            ui.label(s);
        }
        if !self.feed.problem.is_empty() {
            ui.colored_label(WARN, &self.feed.problem);
        }
        ui.separator();
        let mut go = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let mut part = "";
                for r in self.rows.iter().filter(|r| self.wanted(r)) {
                    let p = match (r.state, &r.mark) {
                        (Some(State::Active), Some(_)) => "Active now, nearest first",
                        (Some(State::Between | State::Pending), Some(_)) => "Not active now",
                        (Some(State::Ended), _) => "Ended",
                        _ => "No outline: read the text",
                    };
                    if p != part {
                        ui.add_space(4.0);
                        ui.label(RichText::new(p).strong());
                        part = p;
                    }
                    let [red, g, b] = r.category.rgb();
                    let title = RichText::new(&r.title).color(Color32::from_rgb(red, g, b));
                    egui::CollapsingHeader::new(title)
                        .id_salt(&r.id)
                        .show(ui, |ui| {
                            if let Some(m) = &r.mark {
                                if ui.small_button("Show on map").clicked() {
                                    go = Some(m.clone());
                                }
                            }
                            ui.label(&r.text);
                        });
                    let far = match r.km {
                        Some(0.0) => "you are inside; ".into(),
                        Some(km) => format!("{km:.0} km away; "),
                        None => String::new(),
                    };
                    ui.indent(&r.id, |ui| {
                        ui.label(RichText::new(far + &r.status).small().weak())
                    });
                }
            });
        go
    }
}

impl Drop for Tfrs {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str) -> Entry {
        Entry {
            id: id.into(),
            kind: "VIP".into(),
            about: "Rome, NY".into(),
            created: "11/02/2026".into(),
        }
    }
    fn entries(n: usize) -> Vec<Entry> {
        (0..n).map(|i| entry(&format!("6/{i:04}"))).collect()
    }
    fn sample() -> Vec<u8> {
        std::fs::read("../dispatch-app/tests/tfr/detail_6_4199.xml").unwrap()
    }

    #[test]
    fn list() {
        let j = br#"[ {"notam_id" : "6/4333", "type" : "UAS PUBLIC GATHERING", "facility" : "ZDC",
            "state" : "NC", "description" : "Raleigh, NC", "creation_date" : "11/02/2026"},
            {"notam_id" : "6/4333"}, {"notam_id" : "0/0367", "type": null} ]"#;
        let (v, bad) = parse_list(j).unwrap();
        assert_eq!((v.len(), bad), (2, 0));
        assert_eq!(
            (v[0].kind.as_str(), v[0].about.as_str()),
            ("UAS PUBLIC GATHERING", "Raleigh, NC")
        );
        assert_eq!(parse_list(b"[]").unwrap().0.len(), 0);
        for x in [
            &b"<html>[]"[..],
            b"",
            b"[{\"a\":1}]",
            b"[{\"notam_id\":\"6/1\"}",
            b"[oops]",
        ] {
            assert!(parse_list(x).is_err(), "{}", String::from_utf8_lossy(x));
        }
        assert_eq!(file_name("6/100"), "detail_6_0100.xml");
    }

    #[test]
    fn doubtful_lists_remove_nothing() {
        let mut f = Feed::default();
        f.accept(entries(20), 0, 0).unwrap();
        assert!(f.accept(vec![], 0, MIN).is_err());
        // a sudden drop is believed only when it has lasted half an hour
        assert!(f.accept(entries(5), 0, 2 * MIN).is_err());
        assert!(f.accept(entries(5), 0, 20 * MIN).is_err());
        assert_eq!((f.items.len(), f.listed), (20, Some(0)));
        assert!(f.accept(entries(5), 0, 32 * MIN).unwrap().is_empty());
        assert_eq!(
            f.items.iter().filter(|i| i.missing).count(),
            15,
            "perhaps cancelled"
        );
        assert_eq!(f.accept(entries(5), 0, 42 * MIN).unwrap().len(), 15);
        assert_eq!(f.items.len(), 5);
        // missing from one list only: back to normal
        let mut some = entries(5);
        some.remove(0);
        f.accept(some, 0, 52 * MIN).unwrap();
        f.accept(entries(5), 0, 62 * MIN).unwrap();
        assert!(f.items.len() == 5 && f.items.iter().all(|i| !i.missing));
    }

    #[test]
    fn details_kept_and_read_again() {
        let mut f = Feed::default();
        f.accept(vec![entry("6/4199")], 0, 0).unwrap();
        assert_eq!(f.wanted(0), ["6/4199"]);
        assert!(f.detail("6/4199", Ok(&sample()), 1));
        assert!(f.wanted(AGAIN).is_empty() && f.wanted(AGAIN + 2).len() == 1);
        // a failed read keeps the version before
        assert!(!f.detail("6/4199", Err("timed out".into()), 5));
        assert!(f.items[0].tfr.is_some() && f.wanted(6).len() == 1);
        let now = tfr::time("2026-11-02T15:00").unwrap();
        let rome = LatLon {
            lat: 43.234,
            lon: -75.407,
        };
        let r = row(&f.items[0], now, Some(rome));
        assert_eq!(r.km, Some(0.0), "inside");
        let m = r.mark.unwrap();
        assert!(
            m.call.starts_with("VIP 6/4199, active until Nov 2")
                && m.text.contains("version read before")
        );
        assert!(distance_bearing(m.place.at, rome).0 < 1.0);
        let r = row(
            &f.items[0],
            now,
            Some(LatLon {
                lat: 42.234,
                lon: -75.407,
            }),
        );
        assert!((r.km.unwrap() - 102.0).abs() < 2.0, "{:?}", r.km);
        // over: in the list, not on the map
        let r = row(&f.items[0], now + 24 * 60 * MIN, None);
        assert!(r.state == Some(State::Ended) && r.mark.is_none());
    }

    #[test]
    fn alerts() {
        let dir = std::env::temp_dir().join(format!("dispatch-tfr-alerts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // shifted so that it is in effect now
        let year: i32 = utc_text(utc()).0[..4].parse().unwrap();
        let vip = |id: &str| {
            let s = String::from_utf8(sample()).unwrap();
            s.replace("2026-11-02T18:15", &format!("{}-11-02T18:15", year + 1))
                .replace("<noSeqNo>4199", &format!("<noSeqNo>{}", &id[2..]))
        };
        let feed = |ids: &[&str], read: bool| {
            let mut f = Feed::default();
            f.accept(ids.iter().map(|i| entry(i)).collect(), 0, now_ms())
                .unwrap();
            for id in ids.iter().filter(|_| read) {
                assert!(f.detail(id, Ok(vip(id).as_bytes()), now_ms()));
            }
            f
        };
        let place = |lat, ce_m| {
            let at = LatLon { lat, lon: -75.407 };
            Some(Place { at, ce_m })
        };
        let near = place(43.0, 5000.0);
        let go = |t: &mut Tfrs, f: Feed, home| {
            t.feed = f;
            t.made = None;
            t.poll(home)
        };

        let mut t = Tfrs::new(dir.clone());
        assert!(t.near == Some(NEAR) && t.poll(near).is_empty() && t.seen.is_none());
        // what is in the first list is not news, also when its details come later
        assert!(go(&mut t, feed(&["6/4199"], false), near).is_empty());
        assert!(go(&mut t, feed(&["6/4199"], true), near).is_empty());
        // a new one waits for its details, then for our place, and is said once
        let two = ["6/4199", "6/5000"];
        assert!(go(&mut t, feed(&two, false), near).is_empty());
        assert!(go(&mut t, feed(&two, true), None).is_empty());
        let s = go(&mut t, feed(&two, true), near);
        assert!(
            s.len() == 1 && s[0].contains("6/5000") && s[0].contains("km away"),
            "{s:?}"
        );
        assert!(go(&mut t, feed(&two, true), near).is_empty() && t.alerts == ["6/5000"]);
        // not dismissed: again after a restart. Dismissed: never again
        let mut t = Tfrs::new(dir.clone());
        assert_eq!(go(&mut t, feed(&two, true), near).len(), 1);
        t.dismiss("6/5000");
        let mut t = Tfrs::new(dir.clone());
        assert!(go(&mut t, feed(&two, true), near).is_empty());
        // too far; and perhaps near, as a 4-character grid is only good to 100 km
        let three = ["6/4199", "6/5000", "6/5001"];
        assert!(go(&mut t, feed(&three, true), place(41.8, 5000.0)).is_empty());
        let four = ["6/4199", "6/5000", "6/5001", "6/5002"];
        let s = go(&mut t, feed(&four, true), place(41.8, 108_000.0));
        assert!(s.len() == 1 && s[0].contains("6/5002"), "{s:?}");
        // cancelled: the alert goes too
        assert!(go(&mut t, feed(&three, true), near).is_empty() && !t.has_alerts());
        // switched off
        save(&dir, "alerts", b"off");
        let mut t = Tfrs::new(dir.clone());
        assert!(t.near.is_none());
        assert!(go(&mut t, feed(&["6/4199", "6/6000"], true), near).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn kept_on_disk() {
        let dir = std::env::temp_dir().join(format!("dispatch-tfr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(Feed::load(&dir).listed.is_none());
        save(
            &dir,
            "list.json",
            br#"[{"notam_id":"6/4199","type":"VIP"},{"notam_id":"6/1"}]"#,
        );
        save(&dir, "detail_6_4199.xml", &sample());
        let f = Feed::load(&dir);
        assert_eq!(
            (f.items.len(), f.wanted(now_ms())),
            (2, vec!["6/1".to_string()])
        );
        assert!(f.items[0].tfr.is_some() && now_ms() - f.listed.unwrap() < MIN);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Asks the FAA: cargo test -- --ignored live
    #[test]
    #[ignore]
    fn live() {
        let dir = std::env::temp_dir().join(format!("dispatch-tfr-live-{}", std::process::id()));
        let (tx, _rx) = mpsc::channel();
        let mut f = Feed::default();
        assert!(poll(&mut f, &dir, &|| true, &tx), "{}", f.problem);
        for i in &f.items {
            let w = i.tfr.as_ref().map(|t| t.warnings.clone());
            println!(
                "{} {:?} {} {w:?}",
                i.entry.id,
                row(i, now_ms(), None).status,
                i.error
            );
        }
        assert!(f.items.len() > 3 && f.items.iter().all(|i| i.tfr.is_some()));
        assert_eq!(Feed::load(&dir).items.len(), f.items.len());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
