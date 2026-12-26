// SPDX-License-Identifier: GPL-3.0-or-later
//! The map: reports and stations heard, over a built-in base map (coastlines, lakes, borders,
//! states and cities from Natural Earth, public domain) and the operator's map layers. Drawing it
//! uses the network only if OpenStreetMap is switched on (`osm`).

use crate::kml::Path;
use crate::layers::Layers;
use crate::night::NightView;
use crate::osm::Osm;
use crate::search::{feature_uid, search, Hit, MOST};
use crate::tfrs::Tfrs;
use dispatch_app::geo::{distance_bearing, precision_text, to_maidenhead, LatLon, Place};
use dispatch_app::tak::{Mark, MarkKind};
use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Shape, Stroke};
use std::collections::BTreeMap;

static BASEMAP: &[u8] = include_bytes!("../data/basemap.bin");
const SEA: Color32 = Color32::from_rgb(14, 20, 30);
/// Line colours by layer: coast, lakes, countries, states.
const LINES: [Color32; 4] = [
    Color32::from_rgb(120, 150, 170),
    Color32::from_rgb(60, 90, 120),
    Color32::from_rgb(150, 130, 100),
    Color32::from_rgb(75, 75, 80),
];
const HOME: Color32 = Color32::from_rgb(255, 110, 90);
const LICENCE: Color32 = Color32::from_rgb(140, 140, 150);
const EARTH_M: f64 = 40_075_017.0;
/// Pixels per world width: the whole world in a small panel, to a few km across.
const SCALE: std::ops::RangeInclusive<f64> = 250.0..=4_000_000.0;
/// With OpenStreetMap there is more to see: down to single houses.
const STREETS: f64 = 100_000_000.0;
const MAX_LAT: f64 = 85.0;

/// A point on the Web Mercator world: x and y from 0 to 1, y down.
pub type World = [f64; 2];

pub fn project(p: LatLon) -> World {
    let s = p.lat.clamp(-MAX_LAT, MAX_LAT).to_radians().sin();
    [
        p.lon / 360.0 + 0.5,
        0.5 - ((1.0 + s) / (1.0 - s)).ln() / (4.0 * std::f64::consts::PI),
    ]
}

pub fn unproject(w: World) -> LatLon {
    let y = (0.5 - w[1]) * 2.0 * std::f64::consts::PI;
    LatLon {
        lat: y.sinh().atan().to_degrees(),
        lon: (w[0].rem_euclid(1.0) - 0.5) * 360.0,
    }
}

struct Line {
    layer: usize,
    path: Path,
}

pub struct City {
    pub at: World,
    pub rank: u8,
    pub name: String,
}

/// Read `data/basemap.bin` (format: gen/basemap.py). None if it is damaged.
fn load(mut d: &[u8]) -> Option<(Vec<Line>, Vec<City>)> {
    fn take<const N: usize>(d: &mut &[u8]) -> Option<[u8; N]> {
        let (a, rest) = d.split_first_chunk::<N>()?;
        *d = rest;
        Some(*a)
    }
    fn point(d: &mut &[u8]) -> Option<World> {
        let lon = i16::from_le_bytes(take(d)?) as f64 / 32767.0 * 180.0;
        let lat = i16::from_le_bytes(take(d)?) as f64 / 32767.0 * 90.0;
        Some(project(LatLon { lat, lon }))
    }
    if &take::<5>(&mut d)? != b"DMAP\x01" {
        return None;
    }
    let mut lines = Vec::new();
    for _ in 0..u32::from_le_bytes(take(&mut d)?) {
        let [layer] = take(&mut d)?;
        let n = u16::from_le_bytes(take(&mut d)?);
        let pts = (0..n)
            .map(|_| point(&mut d))
            .collect::<Option<Vec<World>>>()?;
        lines.push(Line {
            layer: (layer as usize).min(LINES.len() - 1),
            path: Path::new(pts),
        });
    }
    let mut cities = Vec::new();
    for _ in 0..u16::from_le_bytes(take(&mut d)?) {
        let at = point(&mut d)?;
        let [rank, len] = take(&mut d)?;
        let (name, rest) = d.split_at_checked(len as usize)?;
        d = rest;
        cities.push(City {
            at,
            rank,
            name: String::from_utf8(name.to_vec()).ok()?,
        });
    }
    d.is_empty().then_some((lines, cities))
}

/// Which part of the world is where on the screen.
#[derive(Clone, Copy)]
struct View {
    rect: Rect,
    center: World,
    scale: f64,
}

impl View {
    fn screen(&self, w: World) -> Pos2 {
        let c = self.rect.center();
        egui::pos2(
            c.x + ((w[0] - self.center[0]) * self.scale) as f32,
            c.y + ((w[1] - self.center[1]) * self.scale) as f32,
        )
    }
    fn world(&self, p: Pos2) -> World {
        let c = self.rect.center();
        [
            self.center[0] + (p.x - c.x) as f64 / self.scale,
            self.center[1] + (p.y - c.y) as f64 / self.scale,
        ]
    }
    /// World edges: west, north, east, south.
    fn edges(&self) -> [f64; 4] {
        let (a, b) = (self.world(self.rect.min), self.world(self.rect.max));
        [a[0], a[1], b[0], b[1]]
    }
    /// The copy of the world (…, -1, 0, 1, …) that puts x nearest the middle of the view.
    fn nearest(&self, w: World) -> World {
        [w[0] + (self.center[0] - w[0]).round(), w[1]]
    }
}

/// Marks drawn as one, because they fall on the same spot.
struct Group<'a> {
    pos: Pos2,
    marks: Vec<&'a Mark>,
}

/// Group marks that would overlap. The most important comes first: reports, then stations, then
/// licence addresses; newest first.
fn group<'a>(marks: impl Iterator<Item = &'a Mark>, v: &View) -> Vec<Group<'a>> {
    const CELL: f64 = 14.0;
    let mut cells: BTreeMap<(i32, i32), Group> = BTreeMap::new();
    for m in marks {
        let w = v.nearest(project(m.place.at));
        let pos = v.screen(w);
        if !v.rect.expand(20.0).contains(pos) {
            continue;
        }
        // cells fixed to the world, so groups don't change while the map is dragged
        let cell = |w: f64| (w * v.scale / CELL).floor() as i32;
        let key = (cell(w[0]), cell(w[1]));
        cells
            .entry(key)
            .or_insert_with(|| Group {
                pos,
                marks: Vec::new(),
            })
            .marks
            .push(m);
    }
    let mut v2: Vec<Group> = cells.into_values().collect();
    for g in &mut v2 {
        g.marks.sort_by(|a, b| {
            (b.kind.cmp(&a.kind))
                .then(b.t.total_cmp(&a.t))
                .then(a.uid.cmp(&b.uid))
        });
        g.pos = v.screen(v.nearest(project(g.marks[0].place.at)));
    }
    // important ones are drawn last, on top
    v2.sort_by_key(|g| g.marks[0].kind);
    v2
}

pub struct MapView {
    lines: Vec<Line>,
    cities: Vec<City>,
    center: World,
    scale: f64,
    /// Move to the operator's grid when it is first known.
    placed: bool,
    stations: bool,
    licence: bool,
    tak: bool,
    grid: bool,
    /// The marks and layer items chosen, by uid.
    chosen: Vec<String>,
    layers: Layers,
    osm: Osm,
    tfrs: Tfrs,
    tfr: bool,
    /// A TFR to go to, from an alert.
    go: Option<Mark>,
    night: NightView,
    query: String,
}

impl MapView {
    /// `dir` is the operator's folder, with map layers and TFRs in it.
    pub fn new(dir: &std::path::Path) -> MapView {
        let (lines, cities) = load(BASEMAP).unwrap_or_default();
        MapView {
            lines,
            cities,
            center: project(LatLon {
                lat: 39.0,
                lon: -96.0,
            }),
            scale: 2500.0,
            placed: false,
            stations: true,
            licence: false,
            tak: true,
            grid: true,
            chosen: Vec::new(),
            layers: Layers::new(dir.join("layers")),
            osm: Osm::new(dir.join("osm")),
            tfrs: Tfrs::new(dir.join("tfr")),
            tfr: true,
            go: None,
            night: NightView::default(),
            query: String::new(),
        }
    }

    /// Keep up with TFRs, also while the map is closed. Returns new alerts as text.
    pub fn watch(&mut self, home: Option<Place>) -> Vec<String> {
        self.tfrs.poll(home)
    }

    pub fn has_alerts(&self) -> bool {
        self.tfrs.has_alerts()
    }

    /// Alerts not dismissed yet. True if the map should be opened to show one.
    pub fn alerts(&mut self, ui: &mut egui::Ui) -> bool {
        let Some(id) = self.tfrs.banner(ui) else {
            return false;
        };
        self.go = self.tfrs.show(&id);
        true
    }

    /// Show everything in `at`, or the world if there is nothing.
    fn fit(&mut self, at: &[LatLon], size: egui::Vec2) {
        let Some(first) = at.first().map(|p| project(*p)) else {
            self.center = [0.5, 0.45];
            self.scale = size.x as f64;
            return;
        };
        let (mut lo, mut hi) = (first, first);
        for p in at {
            let mut w = project(*p);
            w[0] += (first[0] - w[0]).round(); // the short way across the date line
            for i in 0..2 {
                lo[i] = lo[i].min(w[i]);
                hi[i] = hi[i].max(w[i]);
            }
        }
        self.center = [(lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0];
        let room = |px: f32, span: f64| (px as f64 * 0.8) / span.max(1e-9);
        self.scale = room(size.x, hi[0] - lo[0])
            .min(room(size.y, hi[1] - lo[1]))
            .min(20_000.0);
    }

    /// The map panel. Returns a callsign if the operator chose to address one.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        mut marks: Vec<Mark>,
        home: Option<LatLon>,
    ) -> Option<String> {
        if let Some(h) = home.filter(|_| !self.placed) {
            self.center = project(h);
            self.placed = true;
        }
        self.layers.poll(ui.ctx());
        self.layers.window(ui.ctx());
        let show_tfr = self.tfrs.window(ui.ctx()).or(self.go.take());
        self.night.window(ui.ctx(), home, unproject(self.center));
        marks.extend(self.tfrs.marks().cloned());
        let marks = &marks[..];
        let count = |k| marks.iter().filter(|m| m.kind == k).count();
        let mut fit = false;
        ui.horizontal_wrapped(|ui| {
            ui.label(format!("{} reports", count(MarkKind::Report)));
            ui.separator();
            ui.checkbox(
                &mut self.stations,
                format!("Stations ({})", count(MarkKind::Station)),
            )
            .on_hover_text("Stations heard, at the grid they gave on the air");
            ui.checkbox(
                &mut self.licence,
                format!("Licence addresses ({})", count(MarkKind::Licence)),
            )
            .on_hover_text(
                "Stations that gave no grid, at their FCC licence address (US calls). Approximate: \
                 they may be somewhere else. Never sent to TAK.",
            );
            let n = count(MarkKind::Tak);
            if n > 0 {
                ui.checkbox(&mut self.tak, format!("TAK ({n})"))
                    .on_hover_text("Markers and drawings received from TAK devices");
            }
            let n = count(MarkKind::Tfr);
            if n > 0 {
                ui.checkbox(&mut self.tfr, format!("TFRs ({n})"))
                    .on_hover_text("Flight restrictions, from the FAA. Dim: not active now");
            }
            ui.checkbox(&mut self.grid, "Grid");
            let mut osm = self.osm.is_on();
            if ui
                .checkbox(&mut osm, "OpenStreetMap")
                .on_hover_text(
                    "Streets and places from OpenStreetMap under everything else. Uses the \
                     internet while the map is open, so its server sees which area you look at. \
                     Without it, the built-in map needs no network.",
                )
                .changed()
            {
                self.osm.switch(osm);
            }
            let mut dark = self.osm.is_dark();
            if osm
                && ui
                    .checkbox(&mut dark, "Dark")
                    .on_hover_text("OpenStreetMap in dark colours")
                    .changed()
            {
                self.osm.set_dark(dark);
            }
            fit = ui
                .button("Fit")
                .on_hover_text("Show every mark and your station")
                .clicked();
            if ui
                .add_enabled(home.is_some(), egui::Button::new("Home"))
                .on_hover_text("Centre on your grid")
                .clicked()
            {
                self.center = home.map_or(self.center, project);
            }
            ui.toggle_value(&mut self.layers.open, "Layers")
                .on_hover_text("Map files (KMZ, KML) shown on the map, and S2 Underground's maps");
            ui.toggle_value(&mut self.tfrs.open, "TFRs...")
                .on_hover_text("Temporary flight restrictions (US), from the FAA");
            ui.toggle_value(&mut self.night.open, "Night light")
                .on_hover_text("Darkness, moonlight and shadows for a place on the map");
        });
        self.search_box(ui, marks);
        let shown: Vec<&Mark> = marks
            .iter()
            .filter(|m| match m.kind {
                MarkKind::Report => true,
                MarkKind::Station => self.stations,
                MarkKind::Licence => self.licence,
                MarkKind::Tak => self.tak,
                MarkKind::Tfr => self.tfr,
            })
            .collect();

        let mut to = None;
        let chosen: Vec<&Mark> = marks
            .iter()
            .filter(|m| self.chosen.contains(&m.uid))
            .collect();
        let any_layer = self.chosen.iter().any(|c| c.starts_with("layer|"));
        if !chosen.is_empty() || any_layer {
            egui::Panel::bottom("map_details")
                .resizable(true)
                .default_size(170.0)
                .show(ui, |ui| to = self.details(ui, &chosen, home));
        }

        let size = ui.available_size().max(egui::vec2(50.0, 50.0));
        if fit {
            // TFRs are all over the country, and most are of no concern here
            let ours = shown.iter().filter(|m| m.kind != MarkKind::Tfr);
            let at: Vec<LatLon> = ours.map(|m| m.place.at).chain(home).collect();
            self.fit(&at, size);
        }
        if let Some(m) = show_tfr {
            let at: Vec<LatLon> = m.lines.iter().flatten().copied().collect();
            self.fit(&at, size);
            self.tfr = true;
            self.chosen = vec![m.uid];
        }
        let (rect, resp) = ui.allocate_exact_size(size, Sense::click_and_drag());
        self.navigate(ui, rect, &resp);
        let v = View {
            rect,
            center: self.center,
            scale: self.scale,
        };
        let p = ui.painter_at(rect);
        p.rect_filled(rect, 0.0, SEA);
        self.base(&p, &v);
        let mut problem = None;
        if self.osm.is_on() {
            // the built-in map shows wherever there is no tile
            self.city_names(&p, &v);
            problem = self.osm.draw(&p, v.scale, v.edges(), |w| v.screen(w));
        }
        if self.grid {
            let dark = !self.osm.is_on() || self.osm.is_dark();
            grid_lines(&p, &v, self.osm.is_on(), dark);
        }
        if !self.osm.is_on() {
            self.city_names(&p, &v);
        }
        self.draw_layers(&p, &v);
        for m in &chosen {
            // how far off the position may be
            let at = m.place.at;
            let px = m.place.ce_m / (EARTH_M * at.lat.to_radians().cos()) * v.scale;
            let c = v.screen(v.nearest(project(at)));
            let col = Color32::from_rgb(m.rgb[0], m.rgb[1], m.rgb[2]);
            p.circle_stroke(c, px as f32, Stroke::new(1.0, col.gamma_multiply(0.7)));
        }
        if let Some(h) = home {
            let c = v.screen(v.nearest(project(h)));
            p.circle_stroke(c, 7.0, Stroke::new(2.0, HOME));
            p.circle_filled(c, 2.0, HOME);
        }
        // things with an outline, then points
        let outlines: Vec<(&Mark, Vec<Path>)> = shown
            .iter()
            .filter(|m| !m.lines.is_empty())
            .map(|m| (*m, m.lines.iter().map(|l| outline(l)).collect()))
            .collect();
        draw_outlines(&p, &v, &outlines, &self.chosen);
        let points = shown.iter().filter(|m| m.lines.is_empty()).copied();
        let groups = group(points, &v);
        draw_groups(&p, &groups, self.scale);

        let near = |pos: Pos2| {
            groups
                .iter()
                .rev()
                .map(|g| (g.pos.distance(pos), g))
                .filter(|(d, _)| *d < 14.0)
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, g)| g)
        };
        if resp.clicked() {
            if let Some(pos) = resp.interact_pointer_pos() {
                self.chosen = near(pos).map_or(Vec::new(), |g| {
                    g.marks.iter().map(|m| m.uid.clone()).collect()
                });
                self.chosen.extend(outlines_at(&outlines, pos, &v));
                self.chosen.extend(self.items_at(pos, &v));
            }
        }
        if let Some(pos) = resp.hover_pos() {
            let at = unproject(v.world(pos));
            let n = if self.scale > 1e6 { 4 } else { 2 };
            let mut s = format!("{}  {:.n$}, {:.n$}", to_maidenhead(at, 6), at.lat, at.lon);
            if let Some(h) = home {
                let (km, deg) = distance_bearing(h, at);
                s += &format!("  {km:.0} km at {deg:.0}°");
            }
            let at = rect.left_bottom() + egui::vec2(6.0, -4.0);
            boxed(&p, at, Align2::LEFT_BOTTOM, s, 11.0, Color32::LIGHT_GRAY);
            if near(pos).is_some()
                || outlines_at(&outlines, pos, &v).next().is_some()
                || !self.items_at(pos, &v).is_empty()
            {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
        }
        if self.osm.is_on() {
            credit(ui, rect);
            if let Some(e) = problem {
                let at = rect.left_top() + egui::vec2(6.0, 6.0);
                let s = format!("OpenStreetMap: {e}");
                boxed(&p, at, Align2::LEFT_TOP, s, 11.0, HOME);
            }
        }
        to
    }

    fn navigate(&mut self, ui: &egui::Ui, rect: Rect, resp: &egui::Response) {
        let d = resp.drag_delta();
        self.center[0] -= d.x as f64 / self.scale;
        self.center[1] -= d.y as f64 / self.scale;
        if let Some(pos) = resp.hover_pos() {
            let mut k = ui.input(|i| {
                (i.smooth_scroll_delta().y as f64 / 250.0).exp() * i.zoom_delta() as f64
            });
            if resp.double_clicked() {
                k *= 2.0;
            }
            // keep the place under the pointer where it is
            let most = if self.osm.is_on() {
                STREETS
            } else {
                *SCALE.end()
            };
            let new = (self.scale * k).clamp(*SCALE.start(), most);
            let off = pos - rect.center();
            self.center[0] += off.x as f64 * (1.0 / self.scale - 1.0 / new);
            self.center[1] += off.y as f64 * (1.0 / self.scale - 1.0 / new);
            self.scale = new;
        }
        self.center[0] = self.center[0].rem_euclid(1.0);
        self.center[1] = self.center[1].clamp(0.0, 1.0);
    }

    fn base(&self, p: &egui::Painter, v: &View) {
        let [w, _, e, _] = v.edges();
        for copy in w.floor() as i32..=e.floor() as i32 {
            let dx = copy as f64;
            for l in &self.lines {
                if l.layer != 3 || v.scale >= 1200.0 {
                    draw_path(p, v, &l.path, dx, Stroke::new(1.0, LINES[l.layer]));
                }
            }
        }
    }

    fn draw_layers(&self, p: &egui::Painter, v: &View) {
        let [w, _, e, _] = v.edges();
        let mut names: Vec<(Pos2, &str, bool)> = Vec::new();
        for (file, l, icons) in self.layers.shown() {
            for (i, f) in l.feats.iter().enumerate() {
                let picked = || self.chosen.contains(&feature_uid(file, i));
                let [r, g, b, a] = f.color;
                let col = Color32::from_rgba_unmultiplied(r, g, b, a);
                for path in &f.lines {
                    let width = if picked() { f.width + 2.0 } else { f.width };
                    for copy in w.floor() as i32..=e.floor() as i32 {
                        draw_path(p, v, path, copy as f64, Stroke::new(width, col));
                    }
                }
                for q in &f.points {
                    let at = v.screen(v.nearest(*q));
                    if !v.rect.expand(16.0).contains(at) {
                        continue;
                    }
                    match f.icon.and_then(|i| icons.get(i)) {
                        Some(t) => {
                            // KML icons are 32 pixels at scale 1; keep them small enough to
                            // see the map
                            let size = t.size_vec2();
                            let px = (12.0 * f.icon_scale).clamp(12.0, 26.0);
                            let size = size * (px / size.max_elem().max(1.0));
                            let uv = Rect::from_min_max(Pos2::ZERO, egui::pos2(1.0, 1.0));
                            let r = Rect::from_center_size(at, size);
                            p.image(t.id(), r, uv, Color32::WHITE);
                        }
                        None => {
                            p.circle_filled(at, 4.0, col);
                            p.circle_stroke(at, 4.0, Stroke::new(1.0, Color32::BLACK));
                        }
                    }
                    let on = picked();
                    if on {
                        p.circle_stroke(at, 15.0, Stroke::new(2.0, Color32::WHITE));
                    }
                    names.push((at, &f.name, on));
                }
            }
        }
        // names only when there is room for them, or for what was chosen
        let few = names.len() <= 40;
        for (at, name, _) in names.iter().filter(|n| few || n.2).take(60) {
            let short: String = name.chars().take(40).collect();
            let at = *at + egui::vec2(14.0, 0.0);
            boxed(p, at, Align2::LEFT_CENTER, short, 10.0, Color32::LIGHT_GRAY);
        }
    }

    /// The layer items at a place on the screen: points, else lines passing close by.
    fn items_at(&self, pos: Pos2, v: &View) -> Vec<String> {
        let (mut points, mut lines) = (Vec::new(), Vec::new());
        for (file, l, _) in self.layers.shown() {
            for (i, f) in l.feats.iter().enumerate() {
                let hit = |q: &World| v.screen(v.nearest(*q)).distance(pos) < 11.0;
                if f.points.iter().any(hit) {
                    points.push(feature_uid(file, i));
                } else if f.lines.iter().any(|l| near_path(l, pos, v)) {
                    lines.push(feature_uid(file, i));
                }
            }
        }
        if points.is_empty() {
            points = lines;
        }
        points.truncate(100);
        points
    }

    fn search_box(&mut self, ui: &mut egui::Ui, marks: &[Mark]) {
        let mut first = false;
        ui.horizontal(|ui| {
            let r = ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .desired_width((ui.available_width() - 60.0).max(120.0))
                    .hint_text("Find a callsign, word, city, grid, MGRS or lat,lon"),
            );
            first = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if !self.query.is_empty() && ui.button("Clear").clicked() {
                self.query.clear();
            }
        });
        if self.query.trim().is_empty() {
            return;
        }
        let layers = self.layers.shown().map(|(f, l, _)| (f, l));
        let hits = search(&self.query, marks, layers, &self.cities, self.center);
        let mut go: Option<&Hit> = hits.first().filter(|_| first);
        egui::ScrollArea::vertical()
            .id_salt("map_hits")
            .auto_shrink([false, true])
            .max_height(150.0)
            .show(ui, |ui| {
                if hits.is_empty() {
                    ui.label(RichText::new("Nothing found").weak());
                }
                for h in &hits {
                    let title = shorten(&h.title, 50);
                    let kind = shorten(&h.kind, 60);
                    let r = ui.horizontal(|ui| {
                        let r = ui.selectable_label(false, title);
                        ui.add(egui::Label::new(RichText::new(kind).weak()).truncate());
                        r
                    });
                    if r.inner.clicked() {
                        go = Some(h);
                    }
                }
                if hits.len() == MOST {
                    ui.label(RichText::new("More were found: add a word").weak());
                }
            });
        if let Some(h) = go {
            self.center = h.at;
            self.scale = h.scale;
            self.chosen = h.uid.iter().cloned().collect();
        }
    }

    /// City names, the largest first, leaving out those that would run into another.
    fn city_names(&self, p: &egui::Painter, v: &View) {
        let most = match v.scale {
            s if s < 1500.0 => return,
            s if s < 4000.0 => 1,
            s if s < 9000.0 => 3,
            _ => 255,
        };
        let col = Color32::from_gray(135);
        let mut taken: Vec<Rect> = Vec::new();
        for c in self.cities.iter().filter(|c| c.rank <= most) {
            let at = v.screen(v.nearest(c.at));
            if !v.rect.contains(at) {
                continue;
            }
            let g = p.layout_no_wrap(c.name.clone(), FontId::proportional(10.0), col);
            let r = Rect::from_min_size(at + egui::vec2(4.0, -6.0), g.size());
            if taken.iter().any(|t| t.expand(3.0).intersects(r)) {
                continue;
            }
            p.circle_filled(at, 1.5, col);
            p.galley(r.min, g, col);
            taken.push(r);
            if taken.len() >= 60 {
                break;
            }
        }
    }

    /// The marks chosen: what they say, and buttons to address the station.
    fn details(
        &mut self,
        ui: &mut egui::Ui,
        chosen: &[&Mark],
        home: Option<LatLon>,
    ) -> Option<String> {
        let mut to = None;
        let mut close = false;
        let mut v = chosen.to_vec();
        v.sort_by(|a, b| b.kind.cmp(&a.kind).then(b.t.total_cmp(&a.t)));
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for (i, m) in v.iter().take(30).enumerate() {
                    ui.horizontal_wrapped(|ui| {
                        let mut s = m.call.clone();
                        if let Some(h) = home {
                            let (km, deg) = distance_bearing(h, m.place.at);
                            s += &format!("  {km:.0} km at {deg:.0}°");
                            // TAK devices may not say how good a position is
                            if m.place.ce_m > 0.0 {
                                s += &format!(" ({})", precision_text(m.place.ce_m));
                            }
                        }
                        ui.label(RichText::new(s).strong());
                        // names on TAK are not callsigns
                        if !matches!(m.kind, MarkKind::Tak | MarkKind::Tfr)
                            && ui
                                .small_button("Address")
                                .on_hover_text("Put this station in the TX box; nothing is sent")
                                .clicked()
                        {
                            to = Some(m.call.clone());
                        }
                        if i == 0 && ui.small_button("Close").clicked() {
                            close = true;
                        }
                    });
                    ui.label(&m.text);
                    ui.add_space(6.0);
                }
                if v.len() > 30 {
                    ui.label(format!("and {} more: zoom in", v.len() - 30));
                }
                let items = self.layers.shown().flat_map(|(file, l, _)| {
                    let picked = |i| self.chosen.contains(&feature_uid(file, i));
                    let feats = l.feats.iter().enumerate();
                    feats
                        .filter(move |(i, _)| picked(*i))
                        .map(move |(_, f)| (l, f))
                });
                for (n, (l, f)) in items.take(30).enumerate() {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(&f.name).strong());
                        if n == 0 && v.is_empty() && ui.small_button("Close").clicked() {
                            close = true;
                        }
                    });
                    let from = match f.folder.as_str() {
                        "" => l.name.clone(),
                        d if d == l.name => l.name.clone(),
                        d => format!("{}: {d}", l.name),
                    };
                    ui.label(RichText::new(from).weak());
                    ui.label(&f.text);
                    ui.add_space(6.0);
                }
            });
        if close {
            self.chosen.clear();
        }
        to
    }
}

/// Draw a line on the copy of the world `dx` to the east, if it is in view.
fn draw_path(p: &egui::Painter, v: &View, l: &Path, dx: f64, stroke: Stroke) {
    let [w, n, e, s] = v.edges();
    if l.max[0] + dx < w
        || l.min[0] + dx > e
        || l.max[1] < n
        || l.min[1] > s
        || (l.max[0] - l.min[0]).max(l.max[1] - l.min[1]) * v.scale < 2.0
    {
        return;
    }
    // leave out points closer than a pixel or so to the one before
    let mut pts: Vec<Pos2> = Vec::new();
    for (i, q) in l.pts.iter().enumerate() {
        let s = v.screen([q[0] + dx, q[1]]);
        let last = i + 1 == l.pts.len();
        if last || pts.last().is_none_or(|a| a.distance_sq(s) > 1.5) {
            pts.push(s);
        }
    }
    p.add(Shape::line(pts, stroke));
}

/// Does a line pass within a few pixels of `pos`?
fn near_path(l: &Path, pos: Pos2, v: &View) -> bool {
    const NEAR: f32 = 6.0;
    let at = v.world(pos);
    let slack = NEAR as f64 / v.scale;
    // the copy of the world under the pointer
    let dx = (at[0] - (l.min[0] + l.max[0]) / 2.0).round();
    if at[0] < l.min[0] + dx - slack
        || at[0] > l.max[0] + dx + slack
        || at[1] < l.min[1] - slack
        || at[1] > l.max[1] + slack
    {
        return false;
    }
    let on = |q: &World| v.screen([q[0] + dx, q[1]]);
    l.pts.windows(2).any(|w| {
        let (a, b) = (on(&w[0]), on(&w[1]));
        let d = b - a;
        let t = ((pos - a).dot(d) / d.length_sq().max(1e-6)).clamp(0.0, 1.0);
        (a + d * t).distance(pos) < NEAR
    })
}

/// A line on the ground as a path on the world, the short way across the date line.
fn outline(l: &[LatLon]) -> Path {
    let mut last: Option<f64> = None;
    let pts = l.iter().map(|p| {
        let mut w = project(*p);
        w[0] += last.map_or(0.0, |x| (x - w[0]).round());
        last = Some(w[0]);
        w
    });
    Path::new(pts.collect())
}

/// Shapes received from TAK, with their names at the top where there is room.
fn draw_outlines(p: &egui::Painter, v: &View, all: &[(&Mark, Vec<Path>)], chosen: &[String]) {
    let [w, _, e, _] = v.edges();
    let mut names = Vec::new();
    for (m, paths) in all {
        let picked = chosen.contains(&m.uid);
        // the sender's colour, but not so dark that it is lost on this map
        let col = Color32::from_rgb(m.rgb[0], m.rgb[1], m.rgb[2]);
        let light = (col.r().max(col.g()).max(col.b()) as f32 + col.g() as f32) / 255.0;
        let col = col.lerp_to_gamma(Color32::WHITE, (0.45 - light / 3.0).clamp(0.0, 0.4));
        let stroke = Stroke::new(if picked { 4.0 } else { 2.0 }, col);
        let mut size = 0.0f64;
        for l in paths {
            for copy in w.floor() as i32 - 1..=e.floor() as i32 + 1 {
                draw_path(p, v, l, copy as f64, stroke);
            }
            size = size.max((l.max[0] - l.min[0]).max(l.max[1] - l.min[1]) * v.scale);
        }
        let pts = paths.iter().flat_map(|l| &l.pts);
        let top = pts.min_by(|a, b| a[1].total_cmp(&b[1]));
        if let Some(top) = top.filter(|_| size > 60.0 || picked) {
            let at = v.screen(v.nearest(*top)) - egui::vec2(0.0, 4.0);
            if v.rect.contains(at) {
                names.push((picked, size, *m, at, col));
            }
        }
    }
    // what was chosen first, then the largest; none on top of another
    names.sort_by(|a, b| {
        (b.0.cmp(&a.0))
            .then(b.1.total_cmp(&a.1))
            .then(a.2.uid.cmp(&b.2.uid))
    });
    let mut taken: Vec<Rect> = Vec::new();
    for (_, _, m, at, col) in names {
        let g = p.layout_no_wrap(shorten(&m.call, 100), FontId::proportional(10.0), col);
        let r = Align2::CENTER_BOTTOM.anchor_size(at, g.size()).expand(2.0);
        // all of it in view, if it fits: the end may be a warning
        let left = r.left().min(v.rect.right() - r.width()).max(v.rect.left());
        let r = r.translate(egui::vec2(left - r.left(), 0.0));
        if !taken.iter().any(|t| t.intersects(r)) {
            p.rect_filled(r, 2.0, Color32::from_black_alpha(170));
            p.galley(r.min + egui::vec2(2.0, 2.0), g, col);
            taken.push(r);
        }
    }
}

/// At most `most` characters, with a mark where it was cut.
fn shorten(s: &str, most: usize) -> String {
    match s.char_indices().nth(most) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

/// The shapes whose line passes close to a place on the screen.
fn outlines_at<'a>(
    all: &'a [(&'a Mark, Vec<Path>)],
    pos: Pos2,
    v: &'a View,
) -> impl Iterator<Item = String> + 'a {
    all.iter()
        .filter(move |(_, l)| l.iter().any(|l| near_path(l, pos, v)))
        .map(|(m, _)| m.uid.clone())
}

/// Text on a dark box, readable over the map.
/// OpenStreetMap's licence asks for this, always in sight.
fn credit(ui: &mut egui::Ui, map: Rect) {
    let r = Rect::from_min_max(map.right_bottom() - egui::vec2(260.0, 18.0), map.max);
    let mut ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(r.intersect(map))
            .layout(egui::Layout::right_to_left(egui::Align::Center)),
    );
    egui::Frame::new()
        .fill(Color32::from_black_alpha(170))
        .inner_margin(egui::Margin::symmetric(4, 1))
        .show(&mut ui, |ui| {
            let mut link = |s: &str, url: &str| {
                ui.hyperlink_to(RichText::new(s).size(10.0), url);
            };
            link("Fix the map", "https://www.openstreetmap.org/fixthemap");
            link(
                "© OpenStreetMap contributors",
                "https://www.openstreetmap.org/copyright",
            );
        });
}

fn boxed(p: &egui::Painter, at: Pos2, a: Align2, s: String, size: f32, col: Color32) {
    let g = p.layout_no_wrap(s, FontId::proportional(size), col);
    let r = a.anchor_size(at, g.size());
    p.rect_filled(r.expand(2.0), 2.0, Color32::from_black_alpha(170));
    p.galley(r.min, g, col);
}

/// Maidenhead fields (20 x 10 degrees), and squares (2 x 1) when there is room, with names.
fn grid_lines(p: &egui::Painter, v: &View, on_tiles: bool, dark: bool) {
    let square = 2.0 / 360.0 * v.scale > 38.0;
    let (dlon, dlat, chars) = if square {
        (2.0, 1.0, 4)
    } else {
        (20.0, 10.0, 2)
    };
    let line = if on_tiles && dark {
        Color32::from_rgb(85, 105, 130)
    } else {
        Color32::from_rgb(34, 44, 58)
    };
    let line = Stroke::new(1.0, line);
    let [w, n, e, s] = v.edges();
    let (x0, x1) = (
        ((w - 0.5) * 360.0 / dlon).floor() as i32,
        ((e - 0.5) * 360.0 / dlon).ceil() as i32,
    );
    let lat = |y: f64| unproject([0.0, y.clamp(0.0, 1.0)]).lat;
    let (y0, y1) = (
        (lat(s).max(-MAX_LAT) / dlat).floor() as i32,
        (lat(n).min(MAX_LAT) / dlat).ceil() as i32,
    );
    let at = |i: i32, j: f64| {
        let y = project(LatLon {
            lat: j * dlat,
            lon: 0.0,
        })[1];
        v.screen([i as f64 * dlon / 360.0 + 0.5, y])
    };
    for i in x0..=x1 {
        p.vline(at(i, 0.0).x, v.rect.y_range(), line);
    }
    for j in y0..=y1 {
        p.hline(v.rect.x_range(), at(0, j as f64).y, line);
    }
    for i in x0..x1 {
        for j in y0..y1 {
            let corner = at(i, j as f64 + 1.0) + egui::vec2(3.0, 2.0);
            let mid = LatLon {
                lat: (j as f64 + 0.5) * dlat,
                lon: ((i as f64 + 0.5) * dlon + 180.0).rem_euclid(360.0) - 180.0,
            };
            let name = to_maidenhead(mid, chars);
            if on_tiles {
                boxed(p, corner, Align2::LEFT_TOP, name, 10.0, Color32::LIGHT_GRAY);
                continue;
            }
            p.text(
                corner,
                Align2::LEFT_TOP,
                name,
                FontId::monospace(9.0),
                Color32::from_rgb(70, 88, 110),
            );
        }
    }
}

fn draw_groups(p: &egui::Painter, groups: &[Group], scale: f64) {
    // names of plain stations only when zoomed in or few; reports always have one
    let names = scale > 6000.0 || groups.len() < 25;
    let mut taken: Vec<Rect> = Vec::new();
    for g in groups.iter().rev() {
        let m = g.marks[0];
        if matches!(m.kind, MarkKind::Station | MarkKind::Licence) && !names {
            continue;
        }
        let mut s = shorten(&m.call, 60);
        if g.marks.len() > 1 {
            s += &format!(" +{}", g.marks.len() - 1);
        }
        let at = g.pos + egui::vec2(8.0, 0.0);
        let w = 7.0 * s.len() as f32;
        let r = Rect::from_min_size(at - egui::vec2(0.0, 7.0), egui::vec2(w, 14.0));
        if taken.iter().any(|t| t.intersects(r)) {
            continue;
        }
        taken.push(r);
        let col = if m.kind == MarkKind::Licence {
            LICENCE
        } else {
            Color32::WHITE
        };
        boxed(p, at, Align2::LEFT_CENTER, s, 11.0, col);
    }
    for g in groups {
        let m = g.marks[0];
        let col = Color32::from_rgb(m.rgb[0], m.rgb[1], m.rgb[2]);
        match m.kind {
            MarkKind::Report => {
                p.circle_filled(g.pos, 6.0, col);
                p.circle_stroke(g.pos, 6.0, Stroke::new(1.5, Color32::BLACK));
            }
            MarkKind::Tak | MarkKind::Tfr => {
                // a diamond, to tell it from what was heard on the air
                let at = |x, y| g.pos + egui::vec2(x, y);
                let d = vec![at(0.0, -7.0), at(7.0, 0.0), at(0.0, 7.0), at(-7.0, 0.0)];
                let edge = Stroke::new(1.5, Color32::BLACK);
                p.add(Shape::convex_polygon(d, col, edge));
            }
            MarkKind::Station => {
                p.circle_filled(g.pos, 3.5, col);
                p.circle_stroke(g.pos, 3.5, Stroke::new(1.0, Color32::BLACK));
            }
            MarkKind::Licence => {
                p.circle_stroke(g.pos, 3.0, Stroke::new(1.2, LICENCE));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dispatch_app::geo::maidenhead;

    #[test]
    fn base_map_loads() {
        let (lines, cities) = load(BASEMAP).unwrap();
        assert!(lines.len() > 2000 && cities.len() > 1000);
        assert_eq!(cities[0].name, "Tokyo");
        let p = unproject(cities[0].at);
        assert!((p.lat - 35.7).abs() < 0.3 && (p.lon - 139.7).abs() < 0.3);
        assert!(load(&BASEMAP[..BASEMAP.len() - 1]).is_none());
    }

    #[test]
    fn projection_and_view_go_both_ways() {
        let v = View {
            rect: Rect::from_min_size(egui::pos2(100.0, 50.0), egui::vec2(400.0, 300.0)),
            center: project(LatLon {
                lat: 36.5,
                lon: -77.0,
            }),
            scale: 5000.0,
        };
        let at = LatLon {
            lat: 41.7,
            lon: -72.7,
        };
        let back = unproject(v.world(v.screen(project(at))));
        assert!((back.lat - at.lat).abs() < 0.01 && (back.lon - at.lon).abs() < 0.01);
    }

    fn mark(call: &str, kind: MarkKind, grid: &str) -> Mark {
        Mark {
            uid: format!("{call}{kind:?}"),
            kind,
            call: call.into(),
            place: maidenhead(grid).unwrap(),
            t: 0.0,
            rgb: [255; 3],
            text: String::new(),
            lines: Default::default(),
        }
    }

    #[test]
    fn outlines_cross_the_date_line_and_can_be_clicked() {
        let ll = |lat, lon| LatLon { lat, lon };
        let path = outline(&[ll(10.0, 179.0), ll(10.0, -179.0), ll(12.0, -179.0)]);
        assert!(path.max[0] - path.min[0] < 0.01, "the short way");
        let v = View {
            rect: Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 300.0)),
            center: project(ll(10.0, 179.9)),
            scale: 20_000.0,
        };
        let m = mark("ring", MarkKind::Tak, "FM16");
        let all = vec![(&m, vec![path])];
        let hit = |x, y| outlines_at(&all, egui::pos2(x, y), &v).count();
        assert_eq!((hit(200.0, 152.0), hit(200.0, 200.0)), (1, 0));
        assert_eq!(
            (shorten("a°b", 2), shorten("a°b", 3)),
            ("a°…".into(), "a°b".into())
        );
    }

    #[test]
    fn marks_on_one_spot_are_grouped_with_the_report_first() {
        let m = [
            mark("W1AW", MarkKind::Licence, "FM16"),
            mark("K1ABC", MarkKind::Station, "FM16"),
            mark("K1ABC", MarkKind::Report, "FM16"),
            mark("N0CALL", MarkKind::Station, "EM12"),
            mark("DL1ABC", MarkKind::Station, "JO62"), // out of view
        ];
        let v = View {
            rect: Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 300.0)),
            center: project(LatLon {
                lat: 36.5,
                lon: -85.0,
            }),
            scale: 2500.0,
        };
        let g = group(m.iter(), &v);
        assert_eq!(g.len(), 2);
        let last = g.last().unwrap();
        assert_eq!(last.marks.len(), 3);
        assert_eq!(last.marks[0].kind, MarkKind::Report);
    }

    #[test]
    fn fit_goes_the_short_way_across_the_date_line() {
        let mut m = MapView::new(&std::env::temp_dir().join("dispatch-no-layers"));
        let ll = |lon| LatLon { lat: 0.0, lon };
        m.fit(&[ll(179.0), ll(-179.0)], egui::vec2(400.0, 300.0));
        assert!((m.center[0].rem_euclid(1.0) - 0.0).abs() < 1e-9 || m.center[0] == 1.0);
        m.fit(&[], egui::vec2(400.0, 300.0));
        assert_eq!(m.scale, 400.0);
    }
}
