// SPDX-License-Identifier: GPL-3.0-or-later
//! Search on the map: coordinates, callsigns and reports, map layers, and cities, in one box.
//! The idea follows QuickSearch-TAK (S2 Underground, GPL-3.0).

use crate::kml::Layer;
use crate::map::{project, City, World};
use dispatch_app::geo::{parse_location, precision_text};
use dispatch_app::tak::{Mark, MarkKind};

pub struct Hit {
    score: u32,
    pub title: String,
    /// What kind of thing it is, and where it was found.
    pub kind: String,
    pub at: World,
    /// How close to zoom (pixels per world width).
    pub scale: f64,
    /// The mark or layer item to choose.
    pub uid: Option<String>,
}

pub const MOST: usize = 50;

/// How a layer item is named among the things chosen on the map.
pub fn feature_uid(file: &str, i: usize) -> String {
    format!("layer|{file}|{i}")
}

/// How well `words` (lower case) match; None unless every one is found. A name counts for more
/// than other text, and the start of a word for more than the middle.
fn score(words: &[&str], name: &str, all: &str) -> Option<u32> {
    let mut s = 0;
    for w in words {
        s += if name == *w {
            100
        } else if name.starts_with(w) {
            60
        } else if name
            .match_indices(w)
            .any(|(i, _)| !name[..i].ends_with(char::is_alphanumeric))
        {
            40
        } else if name.contains(w) {
            25
        } else if all.contains(w) {
            10
        } else {
            return None;
        };
    }
    Some(s)
}

/// The best matches for what was typed; nearest to `center` first among equals.
pub fn search<'a>(
    query: &str,
    marks: &[Mark],
    layers: impl Iterator<Item = (&'a str, &'a Layer)>,
    cities: &[City],
    center: World,
) -> Vec<Hit> {
    let q = query.trim().to_lowercase();
    let words: Vec<&str> = q.split_whitespace().collect();
    if words.is_empty() {
        return Vec::new();
    }
    let mut v = Vec::new();
    if let Some(p) = parse_location(&q) {
        v.push(Hit {
            score: 1000,
            title: q.to_uppercase(),
            kind: format!("location, {}", precision_text(p.ce_m)),
            at: project(p.at),
            // the whole square in view, but not closer than the base map is good for
            scale: (2e9 / p.ce_m.max(1.0)).clamp(5_000.0, 400_000.0),
            uid: None,
        });
    }
    for m in marks {
        let call = m.call.to_lowercase();
        if let Some(s) = score(&words, &call, &m.text.to_lowercase()) {
            let (more, kind) = match m.kind {
                MarkKind::Report => (6, m.text.lines().next().unwrap_or("report")),
                MarkKind::Tak => (5, m.text.lines().next().unwrap_or("TAK")),
                MarkKind::Tfr => (5, m.text.lines().nth(1).unwrap_or("TFR")),
                MarkKind::Station => (5, "station"),
                MarkKind::Licence => (4, "station, at its licence address"),
            };
            v.push(Hit {
                score: s + more,
                title: m.call.clone(),
                kind: kind.into(),
                at: project(m.place.at),
                scale: 14_000.0,
                uid: Some(m.uid.clone()),
            });
        }
    }
    for (file, l) in layers {
        for (i, f) in l.feats.iter().enumerate() {
            let name = f.lower.split('\n').next().unwrap_or("");
            let Some(s) = score(&words, name, &f.lower) else {
                continue;
            };
            let Some((at, scale)) = place(f) else {
                continue;
            };
            v.push(Hit {
                score: s,
                title: f.name.clone(),
                kind: if f.folder.is_empty() {
                    l.name.clone()
                } else {
                    f.folder.clone()
                },
                at,
                scale,
                uid: Some(feature_uid(file, i)),
            });
        }
    }
    for c in cities {
        let name = c.name.to_lowercase();
        if let Some(s) = score(&words, &name, "") {
            v.push(Hit {
                score: s + 2,
                title: c.name.clone(),
                kind: "city".into(),
                at: c.at,
                scale: 30_000.0,
                uid: None,
            });
        }
    }
    let far = |h: &Hit| {
        let dx = (h.at[0] - center[0]).abs();
        dx.min(1.0 - dx).hypot(h.at[1] - center[1])
    };
    v.sort_by(|a, b| b.score.cmp(&a.score).then(far(a).total_cmp(&far(b))));
    v.truncate(MOST);
    v
}

/// The middle of a layer item, and a scale that shows all of it.
fn place(f: &crate::kml::Feature) -> Option<(World, f64)> {
    if let Some(p) = f.points.first() {
        return Some((*p, 60_000.0));
    }
    let l = f.lines.first()?;
    let (mut lo, mut hi) = (l.min, l.max);
    for l in &f.lines {
        for i in 0..2 {
            lo[i] = lo[i].min(l.min[i]);
            hi[i] = hi[i].max(l.max[i]);
        }
    }
    let span = (hi[0] - lo[0]).max(hi[1] - lo[1]).max(1e-6);
    let mid = [(lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0];
    Some((mid, (300.0 / span).clamp(300.0, 200_000.0)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dispatch_app::geo::{maidenhead, LatLon};

    #[test]
    fn finds_and_ranks() {
        let marks = [Mark {
            uid: "r1".into(),
            kind: MarkKind::Report,
            call: "K1ABC".into(),
            place: maidenhead("FM16").unwrap(),
            t: 0.0,
            rgb: [0; 3],
            text: "Check-in from K1ABC\nNote: WATER FOR 4".into(),
            lines: Default::default(),
        }];
        let kml = "<kml><Folder><name>Relief</name><Placemark><name>Water point</name><Point>\
                   <coordinates>-80,35</coordinates></Point></Placemark></Folder></kml>";
        let layer = crate::kml::open(kml.as_bytes()).unwrap();
        let city = |name: &str, lat, lon| City {
            at: project(LatLon { lat, lon }),
            rank: 1,
            name: name.into(),
        };
        let cities = [
            city("Portland", 45.5, -122.7),
            city("Portland", 43.7, -70.3),
            city("Waterloo", 43.5, -80.5),
        ];
        let from = project(LatLon {
            lat: 40.0,
            lon: -75.0,
        });
        let find = |q: &str| -> Vec<(String, String)> {
            search(q, &marks, [("a.kmz", &layer)].into_iter(), &cities, from)
                .into_iter()
                .map(|h| (h.title, h.kind))
                .collect()
        };
        let s = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(
            find("Water"),
            [
                s("Waterloo", "city"),
                s("Water point", "Relief"),
                s("K1ABC", "Check-in from K1ABC")
            ]
        );
        assert_eq!(find("k1abc water").len(), 1);
        assert_eq!(find("relief"), [s("Water point", "Relief")]);
        assert_eq!(find("em83kx")[0].0, "EM83KX");
        assert_eq!(find("35.1, -80.2")[0].0, "35.1, -80.2");
        assert!(find("nothing here").is_empty() && find("  ").is_empty());
        // of two cities with the same name, the nearer one first
        let h = search("portland", &[], std::iter::empty(), &cities, from);
        assert!(h[0].at[0] > h[1].at[0]);
    }
}
