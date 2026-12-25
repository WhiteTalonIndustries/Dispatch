// SPDX-License-Identifier: GPL-3.0-or-later
//! Structured reports, one readable line each, in JS8-Tactical's format so the two programs
//! understand each other's:
//!
//! ```text
//! #SALUTE S:4 A:LINE AT FUEL STATION L:18S UJ 1234 5678 U:CIVILIANS T:181320Z E:CARS
//! ```
//!
//! Ported from JS8-Tactical (`Reports.kt`; S2 Underground, GPL-3.0).

/// A kind of report: its tag, title and fields (key, label).
#[derive(Debug, PartialEq)]
pub struct Type {
    pub tag: &'static str,
    pub title: &'static str,
    pub fields: &'static [(&'static str, &'static str)],
}

impl Type {
    /// Does it say where (an "L:" field)?
    pub fn has_location(&self) -> bool {
        self.fields.iter().any(|f| f.0 == "L")
    }
}

pub const TYPES: &[Type] = &[
    Type {
        tag: "CHECKIN",
        title: "Check-in",
        fields: &[("S", "Status"), ("L", "Location"), ("N", "Note")],
    },
    Type {
        tag: "SPOT",
        title: "SPOT report",
        fields: &[
            ("S", "Size"),
            ("A", "Activity"),
            ("L", "Location"),
            ("T", "Time"),
        ],
    },
    Type {
        tag: "SALUTE",
        title: "SALUTE report",
        fields: &[
            ("S", "Size"),
            ("A", "Activity"),
            ("L", "Location"),
            ("U", "Unit"),
            ("T", "Time"),
            ("E", "Equipment"),
        ],
    },
    Type {
        tag: "SITREP",
        title: "Situation report",
        fields: &[
            ("S", "Status"),
            ("L", "Location"),
            ("R", "Needs"),
            ("N", "Notes"),
        ],
    },
    Type {
        tag: "POSREP",
        title: "Position report",
        fields: &[("L", "Location"), ("S", "Status"), ("T", "Time")],
    },
    Type {
        tag: "JAM",
        title: "Interference / jamming",
        fields: &[
            ("F", "Frequency"),
            ("Y", "Type"),
            ("S", "Strength"),
            ("E", "Effect"),
            ("L", "Location"),
            ("T", "Time"),
            ("N", "Note"),
        ],
    },
    Type {
        tag: "WX",
        title: "Weather",
        fields: &[
            ("L", "Location"),
            ("T", "Observed"),
            ("C", "Conditions"),
            ("TEMP", "Temperature"),
            ("W", "Wind"),
            ("P", "Pressure"),
            ("R", "Precipitation"),
            ("V", "Visibility"),
        ],
    },
    Type {
        tag: "SWX",
        title: "Solar data",
        fields: &[
            ("F", "Solar flux (SFI)"),
            ("K", "K index"),
            ("T", "Observed"),
        ],
    },
];

#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub kind: &'static Type,
    /// (key, value) in the order sent; empty fields are left out.
    pub values: Vec<(&'static str, String)>,
}

impl Report {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.values
            .iter()
            .rfind(|v| v.0 == key)
            .map(|v| v.1.as_str())
    }

    /// The report as it goes on the air.
    pub fn encode(&self) -> String {
        let mut s = format!("#{}", self.kind.tag);
        for (k, v) in &self.values {
            s += &format!(" {k}:{v}");
        }
        s
    }
}

/// The report type at the start of `word` ("#SITREP").
fn tagged(word: &str) -> Option<&'static Type> {
    let tag = word.strip_prefix('#')?;
    TYPES.iter().find(|t| t.tag == tag)
}

/// The field a word starts ("L:EM83" -> "L").
fn field(kind: &Type, word: &str) -> Option<&'static str> {
    let (k, _) = word.split_once(':')?;
    kind.fields.iter().find(|f| f.0 == k).map(|f| f.0)
}

/// Find a report in a message; its tag may follow other text. None if there is no known tag.
pub fn parse(text: &str) -> Option<Report> {
    let up = text.to_ascii_uppercase();
    let mut words = up.split_whitespace();
    let kind = words.by_ref().find_map(tagged)?;
    let mut values: Vec<(&'static str, String)> = Vec::new();
    for w in words {
        let part = match field(kind, w) {
            Some(k) => {
                values.push((k, String::new()));
                &w[k.len() + 1..]
            }
            None => w,
        };
        if let Some((_, v)) = values.last_mut().filter(|_| !part.is_empty()) {
            if !v.is_empty() {
                v.push(' ');
            }
            v.push_str(part);
        }
    }
    values.retain(|v| !v.1.is_empty());
    Some(Report { kind, values })
}

/// Take fields left empty ("N:") out of a report before it is sent; other text is unchanged.
pub fn tidy(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    let Some(i) = words.iter().position(|w| tagged(w).is_some()) else {
        return text.to_string();
    };
    let kind = tagged(words[i]).unwrap();
    let kept: Vec<&str> = words
        .iter()
        .enumerate()
        .filter(|&(j, w)| {
            let empty = j > i
                && w.ends_with(':')
                && field(kind, w).is_some()
                && words.get(j + 1).is_none_or(|n| field(kind, n).is_some());
            !empty
        })
        .map(|(_, w)| *w)
        .collect();
    kept.join(" ")
}

/// Date-time group of a Unix time: "181342Z".
pub fn dtg(t: f64) -> String {
    let (d, h) = crate::session::utc_text(t);
    format!("{}{}{}Z", &d[8..10], &h[..2], &h[3..5])
}

/// Reports to start from, for the menus: (name, tag, status).
pub const MENU: &[(&str, &str, &str)] = &[
    ("Check-in: good", "CHECKIN", "GOOD"),
    ("Check-in: need", "CHECKIN", "NEED"),
    ("Check-in: emergency", "CHECKIN", "EMERG"),
    ("SITREP: green", "SITREP", "GREEN"),
    ("SITREP: amber", "SITREP", "AMBER"),
    ("SITREP: red", "SITREP", "RED"),
    ("SPOT", "SPOT", ""),
    ("SALUTE", "SALUTE", ""),
    ("Position", "POSREP", ""),
    ("Interference", "JAM", ""),
    ("Weather", "WX", ""),
];

/// A report to fill in, with our location and the time already there.
pub fn template(tag: &str, status: &str, grid: &str, now: f64) -> String {
    let Some(kind) = TYPES.iter().find(|t| t.tag == tag) else {
        return String::new();
    };
    let mut s = format!("#{tag}");
    for (k, _) in kind.fields {
        let v = match *k {
            "S" => status.to_string(),
            "L" => grid.trim().to_ascii_uppercase(),
            "T" => dtg(now),
            _ => String::new(),
        };
        s += &format!(" {k}:{v}");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_encodes() {
        let line = "#SALUTE S:4 A:LINE AT FUEL STATION L:18S UJ 1234 5678 T:181320Z E:CARS";
        let r = parse(line).unwrap();
        assert_eq!(r.kind.tag, "SALUTE");
        assert_eq!(r.get("A"), Some("LINE AT FUEL STATION"));
        assert_eq!(r.get("L"), Some("18S UJ 1234 5678"));
        assert_eq!(r.get("U"), None);
        assert_eq!(r.encode(), line);
        let r = parse("relay from w4qrp #checkin s:good l:em73 n:").unwrap();
        assert_eq!(r.encode(), "#CHECKIN S:GOOD L:EM73");
        let r = parse("#WX L:EM73 T:181320Z TEMP:41F W:NW 15").unwrap();
        assert_eq!((r.get("T"), r.get("TEMP")), (Some("181320Z"), Some("41F")));
        for t in ["#WEATHER RAIN", "NO TAG HERE", "ISSUE#SPOT", ""] {
            assert_eq!(parse(t), None, "{t}");
        }
    }

    #[test]
    fn templates_lose_their_empty_fields_when_sent() {
        // 2026-11-18 13:42 UTC
        let t = template("SITREP", "GREEN", "fm16dv", 1_795_009_320.0);
        assert_eq!(t, "#SITREP S:GREEN L:FM16DV R: N:");
        assert_eq!(tidy(&t), "#SITREP S:GREEN L:FM16DV");
        assert_eq!(
            tidy("@TEAM #SPOT S: 4 A: L:FM16"),
            "@TEAM #SPOT S: 4 L:FM16"
        );
        assert_eq!(tidy("HELLO  N:"), "HELLO  N:");
        assert_eq!(dtg(1_795_009_320.0), "181342Z");
    }
}
