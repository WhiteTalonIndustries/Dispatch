// SPDX-License-Identifier: GPL-3.0-or-later
//! The map: reports and stations heard, over a built-in base map (coastlines, lakes, borders,
//! states and cities from Natural Earth, public domain). It never uses the network.

use dispatch_app::geo::{distance_bearing, precision_text, to_maidenhead, LatLon};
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
const MAX_LAT: f64 = 85.0;

/// A point on the Web Mercator world: x and y from 0 to 1, y down.
type World = [f64; 2];

fn project(p: LatLon) -> World {
    let s = p.lat.clamp(-MAX_LAT, MAX_LAT).to_radians().sin();
    [
        p.lon / 360.0 + 0.5,
        0.5 - ((1.0 + s) / (1.0 - s)).ln() / (4.0 * std::f64::consts::PI),
    ]
}

fn unproject(w: World) -> LatLon {
    let y = (0.5 - w[1]) * 2.0 * std::f64::consts::PI;
    LatLon {
        lat: y.sinh().atan().to_degrees(),
        lon: (w[0].rem_euclid(1.0) - 0.5) * 360.0,
    }
}

struct Line {
    layer: usize,
    pts: Vec<World>,
    min: World,
    max: World,
}

struct City {
    at: World,
    rank: u8,
    name: String,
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
        let (mut min, mut max) = ([f64::MAX; 2], [f64::MIN; 2]);
        for p in &pts {
            for i in 0..2 {
                min[i] = min[i].min(p[i]);
                max[i] = max[i].max(p[i]);
            }
        }
        lines.push(Line {
            layer: (layer as usize).min(LINES.len() - 1),
            pts,
            min,
            max,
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
    const CELL: f32 = 14.0;
    let mut cells: BTreeMap<(i32, i32), Group> = BTreeMap::new();
    for m in marks {
        let pos = v.screen(v.nearest(project(m.place.at)));
        if !v.rect.expand(20.0).contains(pos) {
            continue;
        }
        // cells fixed to the world, so groups don't change while the map is dragged
        let o = v.screen([0.0, 0.0]);
        let key = (
            ((pos.x - o.x) / CELL).floor() as i32,
            ((pos.y - o.y) / CELL).floor() as i32,
        );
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
    grid: bool,
    /// The marks chosen, by uid.
    chosen: Vec<String>,
}

impl MapView {
    pub fn new() -> MapView {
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
            grid: true,
            chosen: Vec::new(),
        }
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
        marks: &[Mark],
        home: Option<LatLon>,
    ) -> Option<String> {
        if let Some(h) = home.filter(|_| !self.placed) {
            self.center = project(h);
            self.placed = true;
        }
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
            ui.checkbox(&mut self.grid, "Grid");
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
        });
        let shown: Vec<&Mark> = marks
            .iter()
            .filter(|m| match m.kind {
                MarkKind::Report => true,
                MarkKind::Station => self.stations,
                MarkKind::Licence => self.licence,
            })
            .collect();

        let mut to = None;
        let chosen: Vec<&Mark> = shown
            .iter()
            .copied()
            .filter(|m| self.chosen.contains(&m.uid))
            .collect();
        if !chosen.is_empty() {
            egui::Panel::bottom("map_details")
                .resizable(true)
                .default_size(170.0)
                .show(ui, |ui| to = self.details(ui, &chosen, home));
        }

        let size = ui.available_size().max(egui::vec2(50.0, 50.0));
        if fit {
            let at: Vec<LatLon> = shown.iter().map(|m| m.place.at).chain(home).collect();
            self.fit(&at, size);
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
        if self.grid {
            grid_lines(&p, &v);
        }
        self.city_names(&p, &v);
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
        let groups = group(shown.iter().copied(), &v);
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
            let hit = resp.interact_pointer_pos().and_then(near);
            self.chosen = hit.map_or(Vec::new(), |g| {
                g.marks.iter().map(|m| m.uid.clone()).collect()
            });
        }
        if let Some(pos) = resp.hover_pos() {
            let at = unproject(v.world(pos));
            let mut s = format!("{}  {:.2}, {:.2}", to_maidenhead(at, 6), at.lat, at.lon);
            if let Some(h) = home {
                let (km, deg) = distance_bearing(h, at);
                s += &format!("  {km:.0} km at {deg:.0}°");
            }
            let at = rect.left_bottom() + egui::vec2(6.0, -4.0);
            boxed(&p, at, Align2::LEFT_BOTTOM, s, 11.0, Color32::LIGHT_GRAY);
            if near(pos).is_some() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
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
            let new = (self.scale * k).clamp(*SCALE.start(), *SCALE.end());
            let off = pos - rect.center();
            self.center[0] += off.x as f64 * (1.0 / self.scale - 1.0 / new);
            self.center[1] += off.y as f64 * (1.0 / self.scale - 1.0 / new);
            self.scale = new;
        }
        self.center[0] = self.center[0].rem_euclid(1.0);
        self.center[1] = self.center[1].clamp(0.0, 1.0);
    }

    fn base(&self, p: &egui::Painter, v: &View) {
        let [w, n, e, s] = v.edges();
        for copy in w.floor() as i32..=e.floor() as i32 {
            let dx = copy as f64;
            for l in &self.lines {
                if (l.layer == 3 && v.scale < 1200.0)
                    || l.max[0] + dx < w
                    || l.min[0] + dx > e
                    || l.max[1] < n
                    || l.min[1] > s
                    || (l.max[0] - l.min[0]).max(l.max[1] - l.min[1]) * v.scale < 2.0
                {
                    continue;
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
                p.add(Shape::line(pts, Stroke::new(1.0, LINES[l.layer])));
            }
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
                    ui.horizontal(|ui| {
                        let mut s = m.call.clone();
                        if let Some(h) = home {
                            let (km, deg) = distance_bearing(h, m.place.at);
                            s += &format!(
                                "  {km:.0} km at {deg:.0}° ({})",
                                precision_text(m.place.ce_m)
                            );
                        }
                        ui.label(RichText::new(s).strong());
                        if ui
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
            });
        if close {
            self.chosen.clear();
        }
        to
    }
}

/// Text on a dark box, readable over the map.
fn boxed(p: &egui::Painter, at: Pos2, a: Align2, s: String, size: f32, col: Color32) {
    let g = p.layout_no_wrap(s, FontId::proportional(size), col);
    let r = a.anchor_size(at, g.size());
    p.rect_filled(r.expand(2.0), 2.0, Color32::from_black_alpha(170));
    p.galley(r.min, g, col);
}

/// Maidenhead fields (20 x 10 degrees), and squares (2 x 1) when there is room, with names.
fn grid_lines(p: &egui::Painter, v: &View) {
    let square = 2.0 / 360.0 * v.scale > 38.0;
    let (dlon, dlat, chars) = if square {
        (2.0, 1.0, 4)
    } else {
        (20.0, 10.0, 2)
    };
    let line = Stroke::new(1.0, Color32::from_rgb(34, 44, 58));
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
            p.text(
                corner,
                Align2::LEFT_TOP,
                to_maidenhead(mid, chars),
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
        if m.kind != MarkKind::Report && !names {
            continue;
        }
        let mut s = m.call.clone();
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
        }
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
        let mut m = MapView::new();
        let ll = |lon| LatLon { lat: 0.0, lon };
        m.fit(&[ll(179.0), ll(-179.0)], egui::vec2(400.0, 300.0));
        assert!((m.center[0].rem_euclid(1.0) - 0.0).abs() < 1e-9 || m.center[0] == 1.0);
        m.fit(&[], egui::vec2(400.0, 300.0));
        assert_eq!(m.scale, 400.0);
    }
}
