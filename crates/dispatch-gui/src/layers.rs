// SPDX-License-Identifier: GPL-3.0-or-later
//! Map layers: KMZ and KML files in ~/.dispatch/layers, dropped on the window or downloaded from
//! S2 Underground's GhostMaps (github.com/s2underground/GhostMaps, CC BY-NC-SA 4.0). The network
//! is used only when the operator asks for the list or a map; the maps then work offline.
//!
//! Choosing the newest version of each map follows GhostMaps-TAK (S2 Underground, GPL-3.0).

use crate::kml::{self, Layer};
use eframe::egui::{self, Color32, ColorImage, RichText, TextureHandle};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

const LIST: &str =
    "https://api.github.com/repos/s2underground/GhostMaps/git/trees/main?recursive=1";
const FILES: &str = "https://raw.githubusercontent.com/s2underground/GhostMaps/main/";
/// Maps over this size are downloaded only after a warning.
const LARGE: u64 = 25_000_000;
/// Largest map downloaded.
const MAX_FILE: u64 = 150_000_000;

/// A map in the GhostMaps repository.
#[derive(Clone, Debug, PartialEq)]
struct Remote {
    path: String,
    size: u64,
    sha: String,
}

impl Remote {
    fn file(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or("")
    }
    fn title(&self) -> String {
        let f = self.file();
        f.strip_suffix(".kmz").unwrap_or(f).replace('_', " ")
    }
    fn archived(&self) -> bool {
        self.path
            .split('/')
            .any(|d| d.to_ascii_lowercase().contains("archive"))
    }
    /// Which map this is, whatever its date and version; and (year, month, day, version).
    fn product(&self) -> (String, (u32, u32, u32, u32)) {
        const MONTHS: [&str; 12] = [
            "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
        ];
        let (dir, _) = self.path.rsplit_once('/').unwrap_or(("", ""));
        let (mut y, mut m, mut d, mut v) = (0, 0, 0, 0);
        let mut key = dir.to_lowercase();
        let title = self.title().to_lowercase();
        for w in title.split([' ', ',', '-']).filter(|w| !w.is_empty()) {
            let month = MONTHS
                .iter()
                .position(|n| w.starts_with(n) && (w.len() == 3 || is_month(w)));
            if let Some(i) = month {
                m = i as u32 + 1;
            } else if let Ok(n) = w.trim_start_matches('v').parse::<u32>() {
                match n {
                    2000..=2100 => y = n,
                    1..=31 if m > 0 && d == 0 => d = n,
                    _ if m > 0 || w.starts_with('v') => v = n,
                    _ => key += &format!(" {w}"),
                }
            } else if w != "export" {
                key += &format!(" {w}");
            }
        }
        (key, (y, m, d, v))
    }
}

fn is_month(w: &str) -> bool {
    [
        "january",
        "february",
        "march",
        "april",
        "june",
        "july",
        "august",
        "september",
        "october",
        "november",
        "december",
    ]
    .contains(&w)
}

/// The string or number after `"key":` in a flat JSON object.
pub fn json_field(obj: &str, key: &str) -> Option<String> {
    let k = format!("\"{key}\"");
    let s = obj[obj.find(&k)? + k.len()..].trim_start();
    let s = s.strip_prefix(':')?.trim_start();
    let Some(s) = s.strip_prefix('"') else {
        return Some(s.chars().take_while(char::is_ascii_digit).collect());
    };
    let mut out: Vec<u16> = Vec::new();
    let mut it = s.chars();
    let mut b = [0; 2];
    while let Some(c) = it.next() {
        let c = match c {
            '"' => return String::from_utf16(&out).ok(),
            '\\' => match it.next()? {
                'u' => {
                    let h: String = it.by_ref().take(4).collect();
                    out.push(u16::from_str_radix(&h, 16).ok()?);
                    continue;
                }
                'n' => '\n',
                't' => '\t',
                c => c,
            },
            c => c,
        };
        out.extend_from_slice(c.encode_utf16(&mut b));
    }
    None
}

/// The KMZ files in GitHub's listing of the repository.
fn parse_list(json: &str) -> Result<Vec<Remote>, String> {
    let i = json
        .find("\"tree\"")
        .ok_or("GitHub's answer has no list of files")?;
    let v: Vec<Remote> = json[i..]
        .split('{')
        .skip(1)
        .filter_map(|o| {
            let path = json_field(o, "path")?;
            path.to_ascii_lowercase().ends_with(".kmz").then_some(())?;
            Some(Remote {
                path,
                size: json_field(o, "size")?.parse().ok()?,
                sha: json_field(o, "sha")?,
            })
        })
        .collect();
    if v.is_empty() {
        return Err("no maps in GitHub's list".into());
    }
    Ok(v)
}

/// The newest version of each map, archives left out: rolling daily maps first, then by date.
fn newest(all: &[Remote]) -> Vec<Remote> {
    let mut v: Vec<(String, (u32, u32, u32, u32), &Remote)> = all
        .iter()
        .filter(|r| !r.archived())
        .map(|r| {
            let (k, d) = r.product();
            (k, d, r)
        })
        .collect();
    v.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
    v.dedup_by(|b, a| a.0 == b.0);
    v.sort_by_key(|x| (!x.0.contains("-day pulls"), std::cmp::Reverse(x.1)));
    v.into_iter().map(|x| x.2.clone()).collect()
}

fn url(path: &str) -> String {
    let mut s = FILES.to_string();
    for b in path.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'.' | b'_' | b'~' => {
                s.push(b as char)
            }
            _ => s += &format!("%{b:02X}"),
        }
    }
    s
}

/// A name that is safe as a file name everywhere.
fn safe_name(s: &str) -> String {
    let n: String = s
        .chars()
        .map(|c| match c {
            c if c.is_alphanumeric() => c,
            ' ' | '-' | '_' | '.' | '(' | ')' | '&' => c,
            _ => '_',
        })
        .collect();
    n.trim_start_matches('.').to_string()
}

/// Fetch over HTTPS with the system's curl (part of macOS, Windows 10 and most Linux systems),
/// which saves Dispatch from carrying its own TLS. At most `most` bytes.
pub fn fetch(url: &str, most: u64, redirects: bool) -> Result<Vec<u8>, String> {
    // large ones get longer, for connections down to about 0.4 Mbit/s
    let seconds = (most / 50_000).max(300);
    let mut c = std::process::Command::new("curl");
    if redirects {
        c.arg("--location");
    }
    c.args(["--fail", "--silent", "--show-error"])
        .args(["--proto", "=https", "--proto-redir", "=https"])
        .args([
            "--connect-timeout",
            "20",
            "--max-time",
            &seconds.to_string(),
        ])
        .args(["--max-filesize", &most.to_string(), "--", url])
        .stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // no console window
    }
    let o = c.output().map_err(|e| format!("can't run curl: {e}"))?;
    if o.status.success() {
        // without --location a redirect ends well, but isn't what was asked for
        if o.stdout.len() as u64 > most {
            return Err("download failed: too large".into());
        }
        return Ok(o.stdout);
    }
    let e = String::from_utf8_lossy(&o.stderr);
    Err(format!("download failed: {}", e.trim()))
}

/// The name git gives a file with these contents, as GitHub's list has it: SHA-1 (FIPS 180-4).
fn blob_sha(data: &[u8]) -> String {
    let mut m = format!("blob {}\0", data.len()).into_bytes();
    m.extend_from_slice(data);
    let bits = m.len() as u64 * 8;
    m.push(0x80);
    m.resize(m.len().next_multiple_of(64), 0);
    if m.len() as u64 * 8 < bits + 72 {
        m.resize(m.len() + 64, 0);
    }
    let end = m.len() - 8;
    m[end..].copy_from_slice(&bits.to_be_bytes());
    let mut h: [u32; 5] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0];
    for block in m.chunks_exact(64) {
        let mut w = [0u32; 80];
        for (w, b) in w.iter_mut().zip(block.chunks_exact(4)) {
            *w = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, w) in w.iter().enumerate() {
            let (f, k) = match i / 20 {
                0 => (b & c | !b & d, 0x5a827999),
                1 => (b ^ c ^ d, 0x6ed9eba1),
                2 => (b & c | b & d | c & d, 0x8f1bbcdc),
                _ => (b ^ c ^ d, 0xca62c1d6u32),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e);
            let t = t.wrapping_add(k).wrapping_add(*w);
            (a, b, c, d, e) = (t, a, b.rotate_left(30), c, d);
        }
        for (h, x) in h.iter_mut().zip([a, b, c, d, e]) {
            *h = h.wrapping_add(x);
        }
    }
    h.iter().map(|x| format!("{x:08x}")).collect()
}

enum State {
    /// Not read (switched off).
    Idle,
    Loading,
    Ready(Layer),
    Failed(String),
}

struct Item {
    file: String,
    on: bool,
    /// Where it came from in GhostMaps, and which version; empty for the operator's own files.
    path: String,
    sha: String,
    state: State,
    icons: Vec<TextureHandle>,
}

enum Msg {
    Read(String, Result<Layer, String>),
    List(Result<Vec<Remote>, String>),
    Got(Remote, Result<Vec<u8>, String>),
    Dropped(String, Result<Vec<u8>, String>),
}

pub struct Layers {
    dir: PathBuf,
    items: Vec<Item>,
    remote: Vec<Remote>,
    listing: bool,
    getting: HashSet<String>,
    everything: bool,
    filter: String,
    error: String,
    /// A large map to be downloaded if the operator says so.
    ask: Option<Remote>,
    pub open: bool,
    tx: mpsc::Sender<Msg>,
    rx: mpsc::Receiver<Msg>,
}

impl Layers {
    pub fn new(dir: PathBuf) -> Layers {
        let (tx, rx) = mpsc::channel();
        let mut l = Layers {
            dir,
            items: Vec::new(),
            remote: Vec::new(),
            listing: false,
            getting: HashSet::new(),
            everything: false,
            filter: String::new(),
            error: String::new(),
            ask: None,
            open: false,
            tx,
            rx,
        };
        let index = std::fs::read_to_string(l.dir.join("layers.txt")).unwrap_or_default();
        let mut files: Vec<String> = std::fs::read_dir(&l.dir)
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter(|f| is_map(f))
            .collect();
        files.sort();
        for file in files {
            let known = index
                .lines()
                .map(|l| l.split('\t').collect::<Vec<_>>())
                .find(|f| f.len() == 4 && f[0] == file);
            let (on, path, sha) = known.map_or((true, "", ""), |f| (f[1] == "1", f[2], f[3]));
            l.items.push(Item {
                file,
                on,
                path: path.into(),
                sha: sha.into(),
                state: State::Idle,
                icons: Vec::new(),
            });
        }
        for i in 0..l.items.len() {
            l.read(i);
        }
        l
    }

    fn save(&self) {
        let s: String = self
            .items
            .iter()
            .map(|i| format!("{}\t{}\t{}\t{}\n", i.file, i.on as u8, i.path, i.sha))
            .collect();
        let _ = std::fs::write(self.dir.join("layers.txt"), s);
    }

    /// Read a layer that is switched on, on its own thread.
    fn read(&mut self, i: usize) {
        let it = &mut self.items[i];
        if !it.on || !matches!(it.state, State::Idle) {
            return;
        }
        it.state = State::Loading;
        let (file, path, tx) = (it.file.clone(), self.dir.join(&it.file), self.tx.clone());
        std::thread::spawn(move || {
            let r = std::fs::read(path)
                .map_err(|e| e.to_string())
                .and_then(|d| kml::open(&d));
            let _ = tx.send(Msg::Read(file, r));
        });
    }

    /// Add a map: keep its file and show it. A file of the same name is replaced.
    fn add(&mut self, name: &str, data: &[u8], from: Option<&Remote>) -> Result<(), String> {
        let file = safe_name(name);
        let part = self.dir.join(format!("{file}.part"));
        std::fs::create_dir_all(&self.dir)
            .and_then(|_| std::fs::write(&part, data))
            .and_then(|_| std::fs::rename(&part, self.dir.join(&file)))
            .map_err(|e| format!("can't save {file}: {e}"))?;
        self.items.retain(|i| i.file != file);
        self.items.push(Item {
            file,
            on: true,
            path: from.map_or(String::new(), |r| r.path.clone()),
            sha: from.map_or(String::new(), |r| r.sha.clone()),
            state: State::Idle,
            icons: Vec::new(),
        });
        self.items.sort_by(|a, b| a.file.cmp(&b.file));
        for i in 0..self.items.len() {
            self.read(i);
        }
        self.save();
        Ok(())
    }

    fn remove(&mut self, file: &str) {
        if let Err(e) = std::fs::remove_file(self.dir.join(file)) {
            if e.kind() != std::io::ErrorKind::NotFound {
                self.error = format!("can't delete {file}: {e}");
                return;
            }
        }
        self.items.retain(|i| i.file != file);
        self.save();
    }

    fn drop_file(&mut self, p: &Path) {
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned());
        self.error.clear();
        self.open = true;
        match name {
            // a large one takes a while to check
            Some(n) if is_map(&n) => {
                let (p, tx) = (p.to_path_buf(), self.tx.clone());
                std::thread::spawn(move || {
                    let d = std::fs::read(p)
                        .map_err(|e| e.to_string())
                        .and_then(|d| kml::open(&d).map(|_| d));
                    let _ = tx.send(Msg::Dropped(n, d));
                });
            }
            _ => self.error = "only .kmz and .kml files can be added to the map".into(),
        }
    }

    fn message(&mut self, m: Msg) {
        match m {
            Msg::Read(file, r) => {
                if let Some(i) = self.items.iter_mut().find(|i| i.file == file) {
                    i.state = r.map_or_else(State::Failed, State::Ready);
                    i.icons.clear();
                }
            }
            Msg::List(r) => {
                self.listing = false;
                match r {
                    Ok(v) => self.remote = v,
                    Err(e) => self.error = e,
                }
            }
            Msg::Dropped(name, data) => {
                if let Err(e) = data.and_then(|d| self.add(&name, &d, None)) {
                    self.error = format!("{name}: {e}");
                }
            }
            Msg::Got(r, data) => {
                self.getting.remove(&r.path);
                let old: Vec<String> = self
                    .items
                    .iter()
                    .filter(|i| !i.path.is_empty() && i.file != safe_name(r.file()))
                    .filter(|i| {
                        let o = Remote {
                            path: i.path.clone(),
                            size: 0,
                            sha: String::new(),
                        };
                        let ((k, was), (key, now)) = (o.product(), r.product());
                        k == key && was < now
                    })
                    .map(|i| i.file.clone())
                    .collect();
                let done = data.and_then(|d| self.add(r.file(), &d, Some(&r)));
                match done {
                    // the new one is safely here: earlier versions of it can go
                    Ok(()) => old.iter().for_each(|f| self.remove(f)),
                    Err(e) => self.error = format!("{}: {e}", r.title()),
                }
            }
        }
    }

    fn get(&mut self, r: &Remote) {
        self.getting.insert(r.path.clone());
        let (r, tx) = (r.clone(), self.tx.clone());
        std::thread::spawn(move || {
            let d = fetch(&url(&r.path), r.size.min(MAX_FILE), true).and_then(|d| {
                if d.len() as u64 != r.size || blob_sha(&d) != r.sha {
                    return Err("changed or cut short on the way: refresh the list".into());
                }
                kml::open(&d).map(|_| d)
            });
            let _ = tx.send(Msg::Got(r, d));
        });
    }

    fn list(&mut self) {
        self.listing = true;
        self.error.clear();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let r = fetch(LIST, LARGE, true).and_then(|d| parse_list(&String::from_utf8_lossy(&d)));
            let _ = tx.send(Msg::List(r));
        });
    }

    /// Newer versions, in the list last received, of the GhostMaps here.
    fn updates(&self) -> Vec<Remote> {
        let mine: Vec<(String, _, &Item)> = self
            .items
            .iter()
            .filter(|i| !i.path.is_empty())
            .map(|i| {
                let (path, sha) = (i.path.clone(), i.sha.clone());
                let (key, date) = Remote { path, size: 0, sha }.product();
                (key, date, i)
            })
            .collect();
        let mut v = newest(&self.remote);
        v.retain(|r| {
            let (key, date) = r.product();
            r.size <= MAX_FILE
                && mine
                    .iter()
                    .any(|m| m.0 == key && (date > m.1 || (r.path == m.2.path && r.sha != m.2.sha)))
                && !mine.iter().any(|m| m.2.path == r.path && m.2.sha == r.sha)
        });
        v
    }

    /// Take finished work and dropped files; call once a frame.
    pub fn poll(&mut self, ctx: &egui::Context) {
        while let Ok(m) = self.rx.try_recv() {
            self.message(m);
        }
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            let f = i.raw.dropped_files.iter();
            f.map(|f| f.path().to_path_buf()).collect()
        });
        for p in dropped {
            self.drop_file(&p);
        }
        for i in &mut self.items {
            if let State::Ready(l) = &i.state {
                if i.on && i.icons.len() < l.icons.len() {
                    i.icons = l
                        .icons
                        .iter()
                        .map(|c| {
                            let img = ColorImage::from_rgba_unmultiplied(c.size, &c.rgba);
                            ctx.load_texture(&i.file, img, egui::TextureOptions::LINEAR)
                        })
                        .collect();
                }
            }
        }
    }

    /// The layers switched on: file name, contents and icon textures.
    pub fn shown(&self) -> impl Iterator<Item = (&str, &Layer, &[TextureHandle])> {
        self.items.iter().filter_map(|i| match &i.state {
            State::Ready(l) if i.on => Some((i.file.as_str(), l, i.icons.as_slice())),
            _ => None,
        })
    }

    /// The window with the maps here and those that can be downloaded.
    pub fn window(&mut self, ctx: &egui::Context) {
        let mut open = self.open;
        egui::Window::new("Map layers")
            .open(&mut open)
            .default_size([520.0, 420.0])
            .show(ctx, |ui| self.contents(ui));
        self.open = open;
        self.warning(ctx);
    }

    /// Ask before a large map is downloaded.
    fn warning(&mut self, ctx: &egui::Context) {
        let Some(r) = self.ask.clone() else {
            return;
        };
        let mut answer = None;
        egui::Window::new("Large map")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_max_width(380.0);
                ui.label(RichText::new(r.title()).strong());
                let mb = r.size as f64 / 1e6;
                ui.label(format!(
                    "This map is {mb:.0} MB. On a slow or metered connection that takes long or \
                     costs money: at 5 Mbit/s, about {:.0} minutes.",
                    (mb * 8.0 / 5.0 / 60.0).ceil()
                ));
                ui.label(
                    "A map this large can also take up to 1 GB of memory, needs some seconds to appear each time \
                     Dispatch starts, and can make the map slower. You can switch it off or \
                     delete it under Layers.",
                );
                ui.horizontal(|ui| {
                    if ui.button("Download anyway").clicked() {
                        answer = Some(true);
                    }
                    if ui.button("Cancel").clicked() {
                        answer = Some(false);
                    }
                });
            });
        if let Some(yes) = answer {
            self.ask = None;
            if yes {
                self.get(&r);
            }
        }
    }

    fn contents(&mut self, ui: &mut egui::Ui) {
        if !self.error.is_empty() {
            ui.colored_label(Color32::from_rgb(255, 110, 90), &self.error);
        }
        let (mut flip, mut gone) = (None, None);
        for (n, i) in self.items.iter().enumerate() {
            ui.horizontal(|ui| {
                let mut on = i.on;
                let title = i.file.rsplit_once('.').map_or(&*i.file, |x| x.0);
                if ui.checkbox(&mut on, title.replace('_', " ")).changed() {
                    flip = Some(n);
                }
                let s = match &i.state {
                    State::Idle => String::new(),
                    State::Loading => "reading...".into(),
                    State::Ready(l) => format!("{} items", l.feats.len()),
                    State::Failed(e) => e.clone(),
                };
                ui.label(RichText::new(s).weak());
                if ui
                    .small_button("Delete")
                    .on_hover_text("Delete this map from Dispatch")
                    .clicked()
                {
                    gone = Some(i.file.clone());
                }
            });
        }
        if self.items.is_empty() {
            ui.label("No maps yet. Drop a .kmz or .kml file on the window, or get one below.");
        }
        if let Some(n) = flip {
            self.items[n].on = !self.items[n].on;
            self.read(n);
            self.save();
        }
        if let Some(f) = gone {
            self.remove(&f);
        }
        ui.separator();
        ui.horizontal(|ui| {
            ui.heading("GhostMaps");
            let label = match (self.listing, self.remote.is_empty()) {
                (true, _) => "Asking...",
                (_, true) => "Show maps to download",
                _ => "Refresh",
            };
            if ui
                .add_enabled(!self.listing, egui::Button::new(label))
                .on_hover_text("Ask GitHub which maps there are (uses the internet)")
                .clicked()
            {
                self.list();
            }
        });
        let new: Vec<Remote> = self
            .updates()
            .into_iter()
            .filter(|r| !self.getting.contains(&r.path))
            .collect();
        if !new.is_empty() {
            let names: Vec<String> = new.iter().map(Remote::title).collect();
            let kb = new.iter().map(|r| r.size).sum::<u64>().div_ceil(1000);
            if ui
                .button(format!("Update {} of your maps ({kb} kB)", new.len()))
                .on_hover_text(names.join("\n"))
                .clicked()
            {
                self.error.clear();
                new.iter().for_each(|r| self.get(r));
            }
        }
        ui.label(
            RichText::new(
                "Maps by S2 Underground, CC BY-NC-SA 4.0: not for commercial use. They are that \
                 group's own assessments; check dates and sources.",
            )
            .small()
            .weak(),
        );
        if self.remote.is_empty() {
            return;
        }
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.filter)
                    .desired_width(180.0)
                    .hint_text("find a map"),
            );
            ui.checkbox(&mut self.everything, "Old versions and archives too");
        });
        let list = if self.everything {
            self.remote.clone()
        } else {
            newest(&self.remote)
        };
        let want = self.filter.to_lowercase();
        let mut get = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, true])
            .max_height(360.0)
            .show(ui, |ui| {
                for r in &list {
                    let path = r.path.replace('_', " ").to_lowercase();
                    if !want.split_whitespace().all(|w| path.contains(w)) {
                        continue;
                    }
                    ui.horizontal(|ui| {
                        let here = self.items.iter().find(|i| i.path == r.path);
                        if self.getting.contains(&r.path) {
                            ui.label("getting...");
                        } else if here.is_some_and(|i| i.sha == r.sha) {
                            ui.label(RichText::new("have it").weak());
                        } else if r.size > MAX_FILE {
                            ui.label(RichText::new("too large").weak())
                                .on_hover_text("Dispatch takes maps up to 150 MB");
                        } else {
                            let b = match here.is_some() {
                                true => "Update",
                                false if r.size > LARGE => "Get (large)...",
                                false => "Get",
                            };
                            if ui.small_button(b).clicked() {
                                get = Some(r.clone());
                            }
                        }
                        ui.label(r.title()).on_hover_text(&r.path);
                        let size = if r.size < 1_000_000 {
                            format!("{} kB", r.size.div_ceil(1000))
                        } else {
                            format!("{:.1} MB", r.size as f64 / 1e6)
                        };
                        ui.label(RichText::new(size).weak());
                    });
                }
            });
        if let Some(r) = get {
            self.error.clear();
            if r.size > LARGE {
                self.ask = Some(r);
            } else {
                self.get(&r);
            }
        }
    }
}

fn is_map(f: &str) -> bool {
    let f = f.to_ascii_lowercase();
    f.ends_with(".kmz") || f.ends_with(".kml")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remote(path: &str) -> Remote {
        Remote {
            path: path.into(),
            size: 1,
            sha: "a".into(),
        }
    }

    #[test]
    fn listing() {
        let j = r#"{"sha":"x","tree":[
          {"path":"README.md","type":"blob","sha":"1","size":71},
          {"path":"Maps (KMZs)/Coeur d'Al\u00e8ne \"A\".kmz","mode":"100644","type":"blob","sha":"2b","size":8568,"url":"u"},
          {"path":"Maps","type":"tree","sha":"3"}],"truncated":false}"#;
        let v = parse_list(j).unwrap();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].path, "Maps (KMZs)/Coeur d'Alène \"A\".kmz");
        assert_eq!((v[0].size, v[0].sha.as_str()), (8568, "2b"));
        assert!(parse_list("{\"message\":\"API rate limit\"}").is_err());
        assert!(
            url(&v[0].path).ends_with("/Maps%20%28KMZs%29/Coeur%20d%27Al%C3%A8ne%20%22A%22.kmz")
        );
        assert_eq!(safe_name("../a:b/è.kmz"), "_a_b_è.kmz");
    }

    #[test]
    fn only_the_newest_of_each_map() {
        let all: Vec<Remote> = [
            "CIP/Master/Picture_December_8_2026_Export_1.kmz",
            "CIP/Master/Picture_December_17_2026_Export_1.kmz",
            "CIP/Master/Picture_November_24_2026_Export_2.kmz",
            "CIP/30-Day Pulls/Picture_Last_30_Days.kmz",
            "Iran/Critical Infrastructure v4.kmz",
            "Iran/Critical Infrastructure v5.kmz",
            "Yemen/FLOT_October_10_2026.kmz",
            "Yemen/FLOT_November_16_2026.kmz",
            "0_Archive/Old_May_1_2026.kmz",
        ]
        .map(remote)
        .to_vec();
        let got: Vec<String> = newest(&all).iter().map(|r| r.title()).collect();
        assert_eq!(
            got,
            [
                "Picture Last 30 Days",
                "Picture December 17 2026 Export 1",
                "FLOT November 16 2026",
                "Critical Infrastructure v5",
            ]
        );
    }

    /// `git hash-object` of this many letters a.
    const SHAS: [(usize, &str); 9] = [
        (45, "69ce1347bb079586eb6ea14ab5116f835ef29639"),
        (46, "50b3bbe915fe104dbbb6786fdcfa310bcfc25d4e"),
        (47, "5e3bf7e629b4908cce461530c17a64365cb47303"),
        (48, "12d42395b020f44bb7710113b31f688d0ebeda7c"),
        (55, "d1985ddc2983785702b9a90effd5aff2f7cfdca4"),
        (56, "1f973e890f52da1f22fa7e5620a628bc4ee74cb3"),
        (57, "d28c6cde5a5ab0b138bd53a288c23e8c011c4171"),
        (64, "71b7a71962774fa5c721e1163f935cb61a0e09e6"),
        (1000, "a50be72b20f0e3f078d252e8e56b11b4bec67509"),
    ];

    #[test]
    fn checksums_and_updates() {
        // git hash-object of an empty file, "hello\n", and lengths around a block's end
        assert_eq!(blob_sha(b""), "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391");
        assert_eq!(
            blob_sha(b"hello\n"),
            "ce013625030ba8dba906f756967f9e9ca394464a"
        );
        SHAS.iter()
            .for_each(|(n, s)| assert_eq!(blob_sha(&vec![b'a'; *n]), *s, "{n}"));

        let dir = std::env::temp_dir().join("dispatch-no-layers-here");
        let mut l = Layers::new(dir);
        let mine = |path: &str, sha: &str| Item {
            file: path.into(),
            on: false,
            path: path.into(),
            sha: sha.into(),
            state: State::Idle,
            icons: Vec::new(),
        };
        l.items = vec![
            mine("M/Flot_May_1_2026.kmz", "a"),
            mine("M/Rolling.kmz", "old"),
            mine("M/Same.kmz", "a"),
            mine("M/Ahead_July_1_2026.kmz", "a"),
            mine("", ""),
        ];
        let all = [
            "M/Flot_June_2_2026.kmz",
            "M/Rolling.kmz",
            "M/Same.kmz",
            "M/Ahead_June_1_2026.kmz",
            "M/Other.kmz",
            "0_Archive/Same_May_1_2027.kmz",
        ];
        l.remote = all.map(remote).to_vec();
        let mut got: Vec<String> = l.updates().into_iter().map(|r| r.path).collect();
        got.sort();
        assert_eq!(got, ["M/Flot_June_2_2026.kmz", "M/Rolling.kmz"]);
    }

    #[test]
    fn kept_switched_and_replaced() {
        let dir = std::env::temp_dir().join(format!("dispatch-layers-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let kml = b"<kml><Placemark><name>A</name><Point><coordinates>1,2</coordinates></Point></Placemark></kml>";
        let z = kml::tests::kmz("doc.kml", kml);
        let wait = |l: &mut Layers| {
            let m = l.rx.recv_timeout(std::time::Duration::from_secs(5));
            l.message(m.unwrap());
        };
        let mut l = Layers::new(dir.clone());
        let old = remote("M/Flot_May_1_2026.kmz");
        l.message(Msg::Got(old, Ok(z.clone())));
        wait(&mut l);
        assert_eq!(l.shown().count(), 1);
        l.add("mine.kml", kml, None).unwrap();
        wait(&mut l);
        // a newer version replaces the old one, and leaves other maps alone
        l.message(Msg::Got(remote("M/Flot_June_2_2026.kmz"), Ok(z)));
        wait(&mut l);
        let files: Vec<&str> = l.items.iter().map(|i| i.file.as_str()).collect();
        assert_eq!(files, ["Flot_June_2_2026.kmz", "mine.kml"]);
        // a failed download changes nothing
        l.message(Msg::Got(remote("M/Flot_July_2_2026.kmz"), Err("x".into())));
        assert_eq!(l.items.len(), 2);
        l.items[1].on = false;
        l.save();
        let mut l = Layers::new(dir.clone());
        wait(&mut l);
        assert_eq!((l.items.len(), l.shown().count()), (2, 1));
        assert_eq!(l.items[0].path, "M/Flot_June_2_2026.kmz");
        l.remove("mine.kml");
        assert!(!dir.join("mine.kml").exists() && l.error.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
