// SPDX-License-Identifier: GPL-3.0-or-later
//! OpenStreetMap under the map, if the operator wants it: picture tiles from tile.openstreetmap.org,
//! fetched with the system's curl and kept in ~/.dispatch/osm.
//!
//! Follows operations.osmfoundation.org/policies/tiles: Dispatch names itself, asks only for tiles
//! in view (never ahead, and no "save this area"), keeps them as long as the server says, asks
//! "changed?" after that, and shows the credit. A file ~/.dispatch/osm/server.txt with an address
//! such as http://192.168.1.5/tiles/{z}/{x}/{y}.png uses another server.

use eframe::egui::{self, Color32, ColorImage, Pos2, Rect, TextureHandle};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

const SERVER: &str = "https://tile.openstreetmap.org/{z}/{x}/{y}.png";
const AGENT: &str = concat!(
    "Dispatch/",
    env!("CARGO_PKG_VERSION"),
    " (+https://github.com/WhiteTalonIndustries/Dispatch)"
);
const MAX_ZOOM: u8 = 19;
/// Tiles for one run of curl, which fetches them over one connection.
const BATCH: usize = 8;
/// Textures kept, 256 kB each.
const TEXTURES: usize = 240;
/// The cache is cut back to three quarters of this when Dispatch starts.
const CACHE: u64 = 300_000_000;
const DAY: i64 = 86_400;

/// Zoom, x, y.
type Tile = (u8, u32, u32);

fn now() -> i64 {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    t.map_or(0, |d| d.as_secs() as i64)
}

/// Where tiles come from, and where they are kept.
#[derive(Clone)]
struct Source {
    url: String,
    dir: PathBuf,
}

/// What is known of a tile in the cache: when to ask again, and the server's name for its version.
#[derive(Debug, PartialEq)]
struct Kept {
    until: i64,
    etag: String,
}

impl Source {
    fn new(dir: &Path) -> Source {
        let own = std::fs::read_to_string(dir.join("server.txt")).unwrap_or_default();
        let own = own.trim();
        let good = (own.starts_with("https://") || own.starts_with("http://"))
            && ["{z}", "{x}", "{y}"].iter().all(|k| own.contains(k))
            && !own
                .contains(|c: char| c.is_whitespace() || c.is_control() || c == '"' || c == '\\');
        if !good {
            return Source {
                url: SERVER.into(),
                dir: dir.join("tiles"),
            };
        }
        // each server has its own cache
        let name: String = own
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .take(100)
            .collect();
        Source {
            url: own.into(),
            dir: dir.join(format!("tiles_{name}")),
        }
    }
    fn tile_url(&self, (z, x, y): Tile) -> String {
        self.url
            .replace("{z}", &z.to_string())
            .replace("{x}", &x.to_string())
            .replace("{y}", &y.to_string())
    }
    fn file(&self, (z, x, y): Tile, ext: &str) -> PathBuf {
        self.dir.join(format!("{z}_{x}_{y}.{ext}"))
    }

    /// A tile from the cache.
    fn read(&self, t: Tile) -> Option<(ColorImage, Kept)> {
        let img = picture(&std::fs::read(self.file(t, "png")).ok()?)?;
        let s = std::fs::read_to_string(self.file(t, "txt")).unwrap_or_default();
        let mut l = s.lines();
        let kept = Kept {
            until: l.next().and_then(|n| n.parse().ok()).unwrap_or(0),
            etag: l.next().unwrap_or("").into(),
        };
        Some((img, kept))
    }

    /// Fetch tiles in turn, up to the first that fails. Unchanged ones (None) are good for longer.
    fn fetch(&self, tiles: &[Tile]) -> (Vec<(Tile, Option<ColorImage>)>, Option<Trouble>) {
        let mut got = Vec::new();
        if let Err(e) = std::fs::create_dir_all(&self.dir) {
            return (
                got,
                Some(Trouble::NoAnswer(format!("can't keep tiles: {e}"))),
            );
        }
        let mut conf = String::new();
        for t in tiles {
            for ext in ["part", "head"] {
                let _ = std::fs::remove_file(self.file(*t, ext));
            }
            if !conf.is_empty() {
                conf += "next\n";
            }
            let mut set = |k: &str, v: &str| {
                let v = v.replace('\\', "\\\\").replace('"', "\\\"");
                conf += &format!("{k} = \"{v}\"\n");
            };
            set("url", &self.tile_url(*t));
            set("output", &self.file(*t, "part").to_string_lossy());
            set("dump-header", &self.file(*t, "head").to_string_lossy());
            set("user-agent", AGENT);
            let only = if self.url.starts_with("https") {
                "=https"
            } else {
                "=http"
            };
            set("proto", only);
            set("connect-timeout", "10");
            set("max-time", "20");
            set("max-filesize", "2000000");
            if let Some((_, k)) = self.read(*t).filter(|(_, k)| !k.etag.is_empty()) {
                set("header", &format!("If-None-Match: {}", k.etag));
            }
            conf += "globoff\nfail\n";
        }
        let said = match curl(&conf) {
            Ok(s) => s,
            Err(e) => return (got, Some(Trouble::NoAnswer(format!("can't run curl: {e}")))),
        };
        let mut trouble = None;
        for t in tiles {
            let head = std::fs::read_to_string(self.file(*t, "head")).unwrap_or_default();
            let part = std::fs::read(self.file(*t, "part"));
            for ext in ["part", "head"] {
                let _ = std::fs::remove_file(self.file(*t, ext));
            }
            if trouble.is_some() {
                continue;
            }
            let (status, kept) = answer(&head, now());
            let img = part.as_deref().ok().and_then(picture);
            match (status, img, part) {
                (304, ..) => {
                    // the server need not repeat the name
                    let old = self.read(*t).map_or(String::new(), |(_, k)| k.etag);
                    let etag = if kept.etag.is_empty() { old } else { kept.etag };
                    self.keep(*t, None, &Kept { etag, ..kept });
                    got.push((*t, None));
                }
                (200, Some(i), Ok(data)) => {
                    self.keep(*t, Some(&data), &kept);
                    got.push((*t, Some(i)));
                }
                (404, ..) => trouble = Some(Trouble::Missing(*t)),
                (0 | 200, ..) => {
                    let e = said.lines().next().unwrap_or("no picture in the answer");
                    trouble = Some(Trouble::NoAnswer(e.into()));
                }
                (s, ..) => trouble = Some(Trouble::Refused(s)),
            }
        }
        (got, trouble)
    }

    fn keep(&self, t: Tile, data: Option<&[u8]>, k: &Kept) {
        let put = |ext: &str, d: &[u8]| {
            let new = self.file(t, "new");
            std::fs::write(&new, d).and_then(|_| std::fs::rename(&new, self.file(t, ext)))
        };
        if data.is_none_or(|d| put("png", d).is_ok()) {
            let _ = put("txt", format!("{}\n{}\n", k.until, k.etag).as_bytes());
        }
    }

    /// Delete the tiles fetched longest ago if the cache has grown over `most` bytes.
    fn prune(&self, most: u64) {
        let mut all: Vec<(std::time::SystemTime, u64, PathBuf)> = std::fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .filter_map(|e| {
                let e = e.ok()?;
                let m = e.metadata().ok()?;
                let p = e.path();
                p.extension().is_some_and(|x| x == "png").then_some(())?;
                Some((m.modified().ok()?, m.len(), p))
            })
            .collect();
        let mut size: u64 = all.iter().map(|a| a.1).sum();
        if size <= most {
            return;
        }
        all.sort();
        for (_, len, p) in all {
            if size <= most / 4 * 3 {
                break;
            }
            let _ = std::fs::remove_file(p.with_extension("txt"));
            let _ = std::fs::remove_file(&p);
            size -= len;
        }
    }
}

#[derive(Debug, PartialEq)]
enum Trouble {
    /// There is no such tile.
    Missing(Tile),
    /// The server doesn't want to, with its status: leave it alone for a good while.
    Refused(u16),
    NoAnswer(String),
}

/// Run curl on a list of requests. Returns what it complained of.
fn curl(conf: &str) -> std::io::Result<String> {
    use std::process::{Command, Stdio};
    let mut c = Command::new("curl");
    c.args(["--silent", "--show-error", "--fail-early", "--config", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // no console window
    }
    let mut child = c.spawn()?;
    if let Some(mut i) = child.stdin.take() {
        i.write_all(conf.as_bytes())?;
    }
    let o = child.wait_with_output()?;
    Ok(String::from_utf8_lossy(&o.stderr).trim().into())
}

/// The status (0: none) and how long to keep the tile, from the headers of an answer.
fn answer(head: &str, now: i64) -> (u16, Kept) {
    let mut status = 0;
    let (mut age, mut most, mut etag) = (0, None, String::new());
    for l in head.lines() {
        if l.starts_with("HTTP/") {
            // a proxy's answer may come first
            let s = l.split_whitespace().nth(1);
            status = s.and_then(|s| s.parse().ok()).unwrap_or(0);
            (age, most, etag) = (0, None, String::new());
        }
        let Some((k, v)) = l.split_once(':') else {
            continue;
        };
        let v = v.trim();
        match k.to_ascii_lowercase().as_str() {
            "age" => age = v.parse().unwrap_or(0),
            "etag" => etag = v.into(),
            "cache-control" => {
                let mut parts = v.split(',').map(str::trim);
                most = parts.find_map(|p| p.strip_prefix("max-age=")?.parse::<i64>().ok());
            }
            _ => {}
        }
    }
    // 7 days is the policy's rule where the server doesn't say
    let left = most.map_or(7 * DAY, |m| m.saturating_sub(age));
    let until = now + left.clamp(3600, 90 * DAY);
    (status, Kept { until, etag })
}

fn picture(png: &[u8]) -> Option<ColorImage> {
    let size = image::ImageReader::with_format(std::io::Cursor::new(png), image::ImageFormat::Png);
    let (w, h) = size.into_dimensions().ok()?;
    if w != h || !(64..=1024).contains(&w) {
        return None;
    }
    let i = image::load_from_memory_with_format(png, image::ImageFormat::Png).ok()?;
    let size = [w as usize, h as usize];
    Some(ColorImage::from_rgba_unmultiplied(size, &i.to_rgba8()))
}

/// What the window and the threads share.
#[derive(Default)]
struct Shared {
    stop: bool,
    /// Tiles in view, middle first, and when that was.
    view: Vec<Tile>,
    at: Option<Instant>,
    /// Looked for in the cache.
    read: HashSet<Tile>,
    /// Not in the cache, or too old.
    need: HashSet<Tile>,
    busy: HashSet<Tile>,
    /// Don't ask the server before this.
    wait: Option<Instant>,
    problem: String,
}

type News = (Tile, ColorImage);

/// Take tiles from the cache as they come into view.
fn reader(src: &Source, sh: &Mutex<Shared>, tx: &mpsc::Sender<News>) {
    src.prune(CACHE);
    loop {
        let next = {
            let mut s = sh.lock().unwrap();
            if s.stop {
                return;
            }
            let t = s.view.iter().find(|t| !s.read.contains(t)).copied();
            t.inspect(|t| {
                s.read.insert(*t);
            })
        };
        let Some(t) = next else {
            std::thread::sleep(Duration::from_millis(40));
            continue;
        };
        let kept = src.read(t).map(|(i, k)| {
            let _ = tx.send((t, i));
            k
        });
        if kept.is_none_or(|k| k.until < now()) {
            sh.lock().unwrap().need.insert(t);
        }
    }
}

/// Fetch tiles that are in view now.
fn fetcher(src: &Source, sh: &Mutex<Shared>, tx: &mpsc::Sender<News>) {
    loop {
        let batch: Vec<Tile> = {
            let mut s = sh.lock().unwrap();
            if s.stop {
                return;
            }
            // not while the map is closed, or the server is to be left alone
            let looking = s.at.is_some_and(|t| t.elapsed() < Duration::from_secs(2));
            let v = if looking && s.wait.is_none_or(|t| t <= Instant::now()) {
                let v = s.view.iter();
                let v = v.filter(|t| s.need.contains(t) && !s.busy.contains(t));
                v.take(BATCH).copied().collect()
            } else {
                Vec::new()
            };
            s.busy.extend(&v);
            v
        };
        if batch.is_empty() {
            std::thread::sleep(Duration::from_millis(60));
            continue;
        }
        let (got, trouble) = src.fetch(&batch);
        let mut s = sh.lock().unwrap();
        for t in &batch {
            s.busy.remove(t);
        }
        if !got.is_empty() {
            s.problem.clear();
        }
        for (t, img) in got {
            s.need.remove(&t);
            if let Some(i) = img {
                let _ = tx.send((t, i));
            }
        }
        let (secs, text) = match trouble {
            None => continue,
            Some(Trouble::Missing(t)) => {
                s.need.remove(&t);
                continue;
            }
            Some(Trouble::Refused(n)) => (900, format!("the server refused ({n})")),
            Some(Trouble::NoAnswer(e)) => (30, e),
        };
        s.wait = Some(Instant::now() + Duration::from_secs(secs));
        s.problem = text;
    }
}

/// The zoom whose tiles are nearest their own size when the world is `scale` points wide.
fn zoom(scale: f64) -> u8 {
    (scale / 256.0).log2().round().clamp(0.0, MAX_ZOOM as f64) as u8
}

/// Tiles in view, as (tile, column, row), middle first. The column goes on past the date line.
fn in_view([w, n, e, s]: [f64; 4], z: u8) -> Vec<(Tile, i64, u32)> {
    let count = 1i64 << z;
    let k = count as f64;
    let row = |y: f64| ((y * k).floor() as i64).clamp(0, count - 1) as u32;
    let mut v = Vec::new();
    for y in row(n)..=row(s) {
        for col in (w * k).floor() as i64..=(e * k).floor() as i64 {
            v.push(((z, col.rem_euclid(count) as u32, y), col, y));
        }
    }
    let (cx, cy) = ((w + e) / 2.0 * k - 0.5, (n + s) / 2.0 * k - 0.5);
    let far = |c: i64, y: u32| (c as f64 - cx).hypot(y as f64 - cy);
    v.sort_by(|a, b| far(a.1, a.2).total_cmp(&far(b.1, b.2)));
    v
}

pub struct Osm {
    dir: PathBuf,
    on: Option<(Arc<Mutex<Shared>>, mpsc::Receiver<News>)>,
    /// Tiles ready to draw, and the frame they were last drawn in.
    ready: HashMap<Tile, (TextureHandle, u64)>,
    frame: u64,
    zoom: (u8, Option<Instant>),
    dark: bool,
}

impl Osm {
    pub fn new(dir: PathBuf) -> Osm {
        let was_on = dir.join("on").exists();
        let dark = !dir.join("light").exists();
        let mut o = Osm {
            dir,
            on: None,
            ready: HashMap::new(),
            frame: 0,
            zoom: (0, None),
            dark,
        };
        if was_on {
            o.start();
        }
        o
    }

    pub fn is_on(&self) -> bool {
        self.on.is_some()
    }

    pub fn is_dark(&self) -> bool {
        self.dark
    }

    /// Dark colours, or the map's own. The tiles are taken from the cache again.
    pub fn set_dark(&mut self, dark: bool) {
        self.dark = dark;
        let flag = self.dir.join("light");
        if dark {
            let _ = std::fs::remove_file(flag);
        } else {
            let _ = std::fs::create_dir_all(&self.dir).and_then(|_| std::fs::write(flag, ""));
        }
        self.ready.clear();
        if let Some((sh, _)) = &self.on {
            sh.lock().unwrap().read.clear();
        }
    }

    fn start(&mut self) {
        let sh = Arc::new(Mutex::new(Shared::default()));
        let (tx, rx) = mpsc::channel();
        let src = Source::new(&self.dir);
        // the policy asks for restraint: two connections at most
        for f in [reader, fetcher, fetcher] {
            let (src, sh, tx) = (src.clone(), sh.clone(), tx.clone());
            std::thread::spawn(move || f(&src, &sh, &tx));
        }
        self.on = Some((sh, rx));
    }

    fn stop(&mut self) {
        if let Some((sh, _)) = self.on.take() {
            sh.lock().unwrap().stop = true;
        }
        self.ready.clear();
    }

    pub fn switch(&mut self, on: bool) {
        let flag = self.dir.join("on");
        self.stop();
        if on {
            let _ = std::fs::create_dir_all(&self.dir).and_then(|_| std::fs::write(flag, ""));
            self.start();
        } else {
            let _ = std::fs::remove_file(flag);
        }
    }

    /// Draw the tiles there are, and ask for the others in view. `edges` are the world edges of
    /// the view, and `screen` puts a world position on the screen. Returns what is wrong, if
    /// anything.
    pub fn draw(
        &mut self,
        p: &egui::Painter,
        scale: f64,
        edges: [f64; 4],
        screen: impl Fn([f64; 2]) -> Pos2,
    ) -> Option<String> {
        let (sh, rx) = self.on.as_ref()?;
        self.frame += 1;
        let ctx = p.ctx();
        for (t, mut img) in rx.try_iter().take(12) {
            if self.dark {
                img.pixels.iter_mut().for_each(darken);
            }
            let tex = ctx.load_texture("osm", img, egui::TextureOptions::LINEAR);
            self.ready.insert(t, (tex, self.frame));
        }
        let tint = if self.dark { Color32::WHITE } else { TINT };
        let z = zoom(scale);
        if self.zoom.0 != z || self.zoom.1.is_none() {
            self.zoom = (z, Some(Instant::now()));
        }
        // while zooming, don't ask for every level on the way
        let settled = self
            .zoom
            .1
            .is_some_and(|t| t.elapsed() > Duration::from_millis(250));
        let view = in_view(edges, z);
        let k = 1.0 / (1u64 << z) as f64;
        let ppp = ctx.pixels_per_point();
        let snap = |q: Pos2| egui::pos2((q.x * ppp).round() / ppp, (q.y * ppp).round() / ppp);
        for (t, col, row) in &view {
            // the tile, or until it is here the part of a coarser one
            let found = (0..=t.0.min(6)).find_map(|up| {
                let a = (t.0 - up, t.1 >> up, t.2 >> up);
                self.ready.contains_key(&a).then_some((a, up))
            });
            let Some((a, up)) = found else {
                continue;
            };
            let part = 1.0 / (1u32 << up) as f32;
            let u = (t.1 - (a.1 << up)) as f32 * part;
            let v = (t.2 - (a.2 << up)) as f32 * part;
            let uv = Rect::from_min_size(egui::pos2(u, v), egui::vec2(part, part));
            let (x, y) = (*col as f64, *row as f64);
            let lo = snap(screen([x * k, y * k]));
            let hi = snap(screen([(x + 1.0) * k, (y + 1.0) * k]));
            if let Some((tex, used)) = self.ready.get_mut(&a) {
                *used = self.frame;
                p.image(tex.id(), Rect::from_min_max(lo, hi), uv, tint);
            }
        }
        let mut s = sh.lock().unwrap();
        s.at = Some(Instant::now());
        s.view.clear();
        if settled {
            s.view.extend(view.iter().map(|v| v.0));
        }
        if self.ready.len() > TEXTURES {
            let mut old: Vec<(u64, Tile)> = self.ready.iter().map(|(t, r)| (r.1, *t)).collect();
            old.sort();
            old.truncate(self.ready.len() - TEXTURES / 4 * 3);
            for (_, t) in old.iter().filter(|o| o.0 != self.frame) {
                self.ready.remove(t);
                s.read.remove(t);
            }
        }
        (!s.problem.is_empty()).then(|| s.problem.clone())
    }
}

impl Drop for Osm {
    fn drop(&mut self) {
        self.stop();
    }
}

/// A little darker than printed, so that marks stand out.
const TINT: Color32 = Color32::from_gray(190);

/// Turn light into dark and dark into light. The hue stays (water is blue), but paler, so that
/// marks stand out.
fn darken(c: &mut Color32) {
    let [r, g, b, a] = c.to_array();
    let turn = 255 - r.max(g).max(b) as i32 - r.min(g).min(b) as i32;
    let grey = 255 - (r as i32 * 30 + g as i32 * 59 + b as i32 * 11) / 100;
    // not quite to black, nor to full white
    let f = |v: u8| (18 + ((v as i32 + turn) + grey) / 2 * 205 / 255) as u8;
    *c = Color32::from_rgba_premultiplied(f(r), f(g), f(b), a);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};

    fn png(shade: u8) -> Vec<u8> {
        let mut v = std::io::Cursor::new(Vec::new());
        let i = image::RgbaImage::from_pixel(256, 256, image::Rgba([shade, 90, 90, 255]));
        i.write_to(&mut v, image::ImageFormat::Png).unwrap();
        v.into_inner()
    }

    /// A tile server on this computer. Returns its address and the requests it gets.
    fn server() -> (String, Arc<Mutex<Vec<String>>>) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/{{z}}/{{x}}/{{y}}.png", l.local_addr().unwrap());
        let log = Arc::new(Mutex::new(Vec::new()));
        let seen = log.clone();
        std::thread::spawn(move || {
            for c in l.incoming() {
                let Ok(mut c) = c else { continue };
                let lines = BufReader::new(c.try_clone().unwrap()).lines();
                let req: Vec<String> = lines
                    .map_while(Result::ok)
                    .take_while(|l| !l.is_empty())
                    .collect();
                let req = req.join("\n");
                let (code, body) = match &req {
                    r if r.contains("/3/7/") => ("404 Not Found", Vec::new()),
                    r if r.contains("/3/6/") => ("429 Too Many Requests", Vec::new()),
                    r if r.contains("If-None-Match: \"v1\"") => ("304 Not Modified", Vec::new()),
                    _ => ("200 OK", png(200)),
                };
                seen.lock().unwrap().push(req);
                let head = format!(
                    "HTTP/1.1 {code}\r\nCache-Control: max-age=172800, stale-if-error=9\r\n\
                     ETag: \"v1\"\r\nAge: 100\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                let _ = c
                    .write_all(head.as_bytes())
                    .and_then(|_| c.write_all(&body));
            }
        });
        (url, log)
    }

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("dispatch osm {name} {}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn headers() {
        let (s, k) = answer(
            "HTTP/1.1 200 Connection established\r\n\r\nHTTP/2 200 \r\ncache-control: \
             public, max-age=100000\r\nage: 40000\r\netag: W/\"ab:c\"\r\n",
            5,
        );
        assert_eq!((s, k.until, &*k.etag), (200, 60_005, "W/\"ab:c\""));
        assert_eq!(answer("HTTP/2 503\r\n", 0).0, 503);
        assert_eq!(answer("HTTP/2 200\r\n", 0).1.until, 7 * DAY);
        assert_eq!(answer("", 0).0, 0);
    }

    #[test]
    fn tiles_in_view() {
        assert_eq!((zoom(256.0), zoom(700.0), zoom(1e12)), (0, 1, 19));
        assert_eq!(zoom(1.0), 0);
        // over the date line, and past the pole
        let v = in_view([0.9, -0.1, 1.1, 0.3], 2);
        let mut t: Vec<Tile> = v.iter().map(|v| v.0).collect();
        t.sort();
        assert_eq!(t, [(2, 0, 0), (2, 0, 1), (2, 3, 0), (2, 3, 1)]);
        assert!(v.iter().any(|v| v.0 .1 == 0 && v.1 == 4));
        assert_eq!(in_view([0.0, 0.0, 0.999, 0.999], 3).len(), 64);
        assert_eq!(in_view([0.40, 0.40, 0.60, 0.60], 5)[0].0 .0, 5);
    }

    #[test]
    fn dark_colours() {
        let dark = |r, g, b| {
            let mut c = Color32::from_rgb(r, g, b);
            darken(&mut c);
            c.to_array()
        };
        assert_eq!(dark(255, 255, 255), [18, 18, 18, 255]);
        assert_eq!(dark(0, 0, 0), [223, 223, 223, 255]);
        let [r, g, b, _] = dark(170, 211, 223); // water
        assert!(r < g && g < b && b < 90);
        // remembered
        let d = folder("dark");
        assert!(Osm::new(d.clone()).is_dark());
        Osm::new(d.clone()).set_dark(false);
        assert!(!Osm::new(d.clone()).is_dark());
        Osm::new(d.clone()).set_dark(true);
        assert!(Osm::new(d.clone()).is_dark());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn own_server() {
        let d = folder("own");
        assert_eq!(Source::new(&d).url, SERVER);
        for bad in [
            "ftp://a/{z}/{x}/{y}",
            "https://a/{z}/{x}",
            "https://a/{z}/{x}/{y}\nurl = x",
        ] {
            std::fs::write(d.join("server.txt"), bad).unwrap();
            assert_eq!(Source::new(&d).url, SERVER);
        }
        std::fs::write(d.join("server.txt"), "http://10.0.0.2/{z}/{x}/{y}.png\n").unwrap();
        let s = Source::new(&d);
        assert_eq!(s.tile_url((3, 1, 2)), "http://10.0.0.2/3/1/2.png");
        assert_ne!(s.dir, d.join("tiles"));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn fetched_kept_and_asked_again() {
        let d = folder("fetch");
        let (url, log) = server();
        let dir = d.join("tiles here");
        let s = Source { url, dir };
        let (got, bad) = s.fetch(&[(3, 1, 2), (3, 1, 3)]);
        assert!(
            got.len() == 2 && got[0].1.is_some() && bad.is_none(),
            "{bad:?}"
        );
        let (_, k) = s.read((3, 1, 2)).unwrap();
        assert_eq!(k.etag, "\"v1\"");
        assert!((172_600..=172_900).contains(&(k.until - now())));
        let first = log.lock().unwrap()[0].clone();
        assert!(
            first.starts_with("GET /3/1/2.png") && first.contains(&format!("User-Agent: {AGENT}"))
        );
        assert!(!first.contains("Referer") && !first.contains("If-None-Match"));
        // too old: asked whether it changed, and kept
        s.keep(
            (3, 1, 2),
            None,
            &Kept {
                until: 5,
                etag: "\"v1\"".into(),
            },
        );
        let (got, bad) = s.fetch(&[(3, 1, 2)]);
        assert!(got == [((3, 1, 2), None)] && bad.is_none());
        assert!(s.read((3, 1, 2)).unwrap().1.until > now());
        // stops at the first failure; no leftovers
        let (got, bad) = s.fetch(&[(3, 0, 0), (3, 7, 0), (3, 0, 1)]);
        assert!(got.len() == 1 && bad == Some(Trouble::Missing((3, 7, 0))));
        let (_, bad) = s.fetch(&[(3, 6, 0), (3, 0, 1)]);
        assert_eq!(bad, Some(Trouble::Refused(429)));
        let left = std::fs::read_dir(&s.dir).unwrap().filter(|e| {
            let p = e.as_ref().unwrap().path();
            !p.extension().is_some_and(|x| x == "png" || x == "txt")
        });
        assert_eq!(left.count(), 0);
        // nobody there
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/{{z}}/{{x}}/{{y}}", l.local_addr().unwrap());
        drop(l);
        let gone = Source {
            url,
            dir: s.dir.clone(),
        };
        assert!(
            matches!(gone.fetch(&[(3, 0, 1)]).1, Some(Trouble::NoAnswer(e)) if e.contains("curl"))
        );
        s.prune(10);
        assert_eq!(std::fs::read_dir(&s.dir).unwrap().count(), 0);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn asks_only_for_what_is_looked_at() {
        let d = folder("run");
        let (url, log) = server();
        std::fs::write(d.join("server.txt"), &url).unwrap();
        let mut o = Osm::new(d.clone());
        assert!(!o.is_on());
        o.switch(true);
        let sh = o.on.as_ref().unwrap().0.clone();
        let count = || log.lock().unwrap().len();
        let wait = |n: usize| {
            for _ in 0..100 {
                if count() >= n {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            std::thread::sleep(Duration::from_millis(300));
            assert_eq!(count(), n);
        };
        let look = |t: &[Tile]| {
            let mut s = sh.lock().unwrap();
            s.view = t.to_vec();
            s.at = Some(Instant::now());
        };
        look(&[(3, 1, 1), (3, 1, 2)]);
        wait(2);
        assert_eq!(o.on.as_ref().unwrap().1.try_iter().count(), 2);
        // from the cache next time
        sh.lock().unwrap().read.clear();
        look(&[(3, 1, 1)]);
        wait(2);
        assert_eq!(o.on.as_ref().unwrap().1.try_iter().count(), 1);
        // refused: then nothing more is asked
        look(&[(3, 6, 1)]);
        wait(3);
        look(&[(3, 2, 1)]);
        wait(3);
        assert!(sh.lock().unwrap().problem.contains("429"));
        assert!(Osm::new(d.clone()).is_on());
        o.switch(false);
        assert!(!Osm::new(d.clone()).is_on() && sh.lock().unwrap().stop);
        std::fs::remove_dir_all(d).unwrap();
    }
}
