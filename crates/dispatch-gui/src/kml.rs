// SPDX-License-Identifier: GPL-3.0-or-later
//! KMZ and KML map files: points with their icons, lines and outlines, names and descriptions.
//! Nothing a file refers to on the network is ever fetched.

use crate::map::{project, World};
use dispatch_app::geo::LatLon;
use flate2::read::DeflateDecoder;
use quick_xml::events::{BytesStart, Event};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};

/// Largest KML text and icon file read, uncompressed (a small file can unpack to gigabytes). The
/// KML is read as a stream, so only what is kept of it takes memory.
const MAX_KML: u64 = 1_000_000_000;
const MAX_ICON: u64 = 4_000_000;
/// Longest description kept, characters.
const MAX_TEXT: usize = 6000;

pub struct Icon {
    pub size: [usize; 2],
    pub rgba: Vec<u8>,
}

/// A line, with its extent for quick drawing.
#[derive(Clone, Debug, PartialEq)]
pub struct Path {
    pub pts: Vec<World>,
    pub min: World,
    pub max: World,
}

impl Path {
    pub fn new(pts: Vec<World>) -> Path {
        let (mut min, mut max) = ([f64::MAX; 2], [f64::MIN; 2]);
        for p in &pts {
            for i in 0..2 {
                min[i] = min[i].min(p[i]);
                max[i] = max[i].max(p[i]);
            }
        }
        Path { pts, min, max }
    }
}

#[derive(Default)]
pub struct Feature {
    pub name: String,
    pub folder: String,
    /// The description as plain text.
    pub text: String,
    /// Name, folder and text in lower case, to search.
    pub lower: String,
    pub points: Vec<World>,
    pub lines: Vec<Path>,
    /// Index in `Layer::icons`.
    pub icon: Option<usize>,
    pub icon_scale: f32,
    /// Line colour, RGBA.
    pub color: [u8; 4],
    pub width: f32,
}

#[derive(Default)]
pub struct Layer {
    pub name: String,
    pub icons: Vec<Icon>,
    pub feats: Vec<Feature>,
}

#[derive(Clone, Default)]
struct Style {
    href: Option<String>,
    scale: Option<f32>,
    line: Option<[u8; 4]>,
    fill: Option<[u8; 4]>,
    width: Option<f32>,
}

/// Read a .kmz or .kml file.
pub fn open(data: &[u8]) -> Result<Layer, String> {
    if !data.starts_with(b"PK") {
        return parse(data, &mut |_| None);
    }
    let files = zip_files(data).ok_or("not a readable KMZ file")?;
    let doc = files
        .iter()
        .filter(|f| f.name.to_ascii_lowercase().ends_with(".kml"))
        .min_by_key(|f| (f.name.matches('/').count(), !f.name.ends_with("doc.kml")))
        .ok_or("no KML in this file")?;
    let raw = packed(data, doc).ok_or("damaged KMZ file")?;
    let text: Box<dyn Read> = match doc.method {
        0 => Box::new(raw),
        8 => Box::new(DeflateDecoder::new(raw)),
        m => return Err(format!("unknown compression {m} in the KMZ file")),
    };
    let text = Capped {
        from: text,
        left: MAX_KML,
    };
    let base = doc.name.rfind('/').map_or("", |i| &doc.name[..=i]);
    parse(BufReader::new(text), &mut |href| {
        let want = format!("{base}{href}");
        let f = files.iter().find(|f| f.name == want)?;
        let png = unzip(data, f, MAX_ICON).ok()?;
        let i = image::load_from_memory_with_format(&png, image::ImageFormat::Png).ok()?;
        let i = if i.width().max(i.height()) > 64 {
            i.thumbnail(64, 64)
        } else {
            i
        }
        .to_rgba8();
        Some(Icon {
            size: [i.width() as usize, i.height() as usize],
            rgba: i.into_raw(),
        })
    })
}

struct Zipped {
    name: String,
    method: u16,
    packed: usize,
    at: usize,
}

fn u16_at(d: &[u8], i: usize) -> Option<usize> {
    Some(u16::from_le_bytes(d.get(i..i + 2)?.try_into().ok()?) as usize)
}

fn u32_at(d: &[u8], i: usize) -> Option<usize> {
    Some(u32::from_le_bytes(d.get(i..i + 4)?.try_into().ok()?) as usize)
}

/// The files in a zip archive, from its central directory.
fn zip_files(d: &[u8]) -> Option<Vec<Zipped>> {
    // the end record is in the last 22 bytes plus a comment of up to 65,535
    let from = d.len().saturating_sub(22 + 65_535);
    let end = from + d[from..].windows(4).rposition(|w| w == b"PK\x05\x06")?;
    let n = u16_at(d, end + 10)?;
    let mut i = u32_at(d, end + 16)?;
    let mut v = Vec::new();
    for _ in 0..n {
        if d.get(i..i + 4)? != b"PK\x01\x02" {
            return None;
        }
        let (name, extra, note) = (u16_at(d, i + 28)?, u16_at(d, i + 30)?, u16_at(d, i + 32)?);
        v.push(Zipped {
            name: String::from_utf8_lossy(d.get(i + 46..i + 46 + name)?).replace('\\', "/"),
            method: u16_at(d, i + 10)? as u16,
            packed: u32_at(d, i + 20)?,
            at: u32_at(d, i + 42)?,
        });
        i += 46 + name + extra + note;
    }
    Some(v)
}

/// Gives up on a file that goes on for too long.
struct Capped<R> {
    from: R,
    left: u64,
}

impl<R: Read> Read for Capped<R> {
    fn read(&mut self, to: &mut [u8]) -> std::io::Result<usize> {
        let n = self.from.read(to)?;
        self.left = self
            .left
            .checked_sub(n as u64)
            .ok_or_else(|| std::io::Error::other("too large when unpacked"))?;
        Ok(n)
    }
}

/// A file as it is in the archive, still packed.
fn packed<'a>(d: &'a [u8], f: &Zipped) -> Option<&'a [u8]> {
    let start = f.at.checked_add(30)? + u16_at(d, f.at + 26)? + u16_at(d, f.at + 28)?;
    d.get(start..start.checked_add(f.packed)?)
}

fn unzip(d: &[u8], f: &Zipped, max: u64) -> Result<Vec<u8>, String> {
    let body = packed(d, f).ok_or("damaged KMZ file")?;
    let mut out = Vec::new();
    match f.method {
        0 => out = body.to_vec(),
        8 => {
            DeflateDecoder::new(body)
                .take(max + 1)
                .read_to_end(&mut out)
                .map_err(|e| format!("damaged KMZ file: {e}"))?;
        }
        m => return Err(format!("unknown compression {m} in the KMZ file")),
    }
    if out.len() as u64 > max {
        return Err(format!("too large: over {} MB unpacked", max / 1_000_000));
    }
    Ok(out)
}

fn attr(e: &BytesStart, name: &str) -> String {
    let a = e.try_get_attribute(name).ok().flatten();
    a.map(|a| entities(&String::from_utf8_lossy(&a.value)))
        .unwrap_or_default()
}

/// KML colours are aabbggrr.
fn color(s: &str) -> Option<[u8; 4]> {
    let v = u32::from_str_radix(s.trim(), 16).ok()?;
    let [a, b, g, r] = v.to_be_bytes();
    Some([r, g, b, a])
}

/// "lon,lat[,alt] lon,lat ...".
fn coordinates(s: &str) -> Vec<World> {
    s.split_whitespace()
        .filter_map(|t| {
            let mut n = t.split(',').map(|v| v.parse::<f64>().ok());
            let (lon, lat) = (n.next()??, n.next()??);
            (lon.abs() <= 360.0 && lat.abs() <= 90.0).then(|| project(LatLon { lat, lon }))
        })
        .collect()
}

/// Leave out the points of a long line that are within about 5 m of the one before.
fn thin(mut p: Vec<World>) -> Vec<World> {
    const NEAR: f64 = 1.2e-7;
    let Some(&end) = p.last().filter(|_| p.len() > 50) else {
        return p;
    };
    p.dedup_by(|b, a| (b[0] - a[0]).hypot(b[1] - a[1]) < NEAR);
    if p.last() != Some(&end) {
        p.push(end);
    }
    p.shrink_to_fit();
    p
}

fn parse(kml: impl BufRead, icon: &mut dyn FnMut(&str) -> Option<Icon>) -> Result<Layer, String> {
    let mut r = quick_xml::Reader::from_reader(kml);
    let mut raw = Vec::new();
    r.config_mut().check_end_names = false;
    r.config_mut().expand_empty_elements = true;
    let mut layer = Layer::default();
    let mut styles: HashMap<String, Style> = HashMap::new();
    let mut maps: HashMap<String, String> = HashMap::new();
    let mut stack: Vec<String> = Vec::new();
    let mut folders: Vec<String> = Vec::new();
    let mut buf = String::new();
    // the shared <Style> or <StyleMap> being read, and which half of a map
    let (mut id, mut style, mut pair) = (String::new(), Style::default(), String::new());
    // the placemark being read, its shared style and its own
    let mut cur: Option<(Feature, String, Style)> = None;
    let mut found: Vec<(Feature, String, Style)> = Vec::new();
    let mut data_name = String::new();
    loop {
        raw.clear();
        let ev = r.read_event_into(&mut raw).map_err(|e| match e {
            quick_xml::Error::Io(e) => format!("can't unpack it: {e}"),
            e => format!("not readable as KML (at byte {}): {e}", r.buffer_position()),
        })?;
        match ev {
            Event::Eof => break,
            Event::Start(e) => {
                let n = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                match n.as_str() {
                    "Placemark" => cur = Some(Default::default()),
                    "Folder" => folders.push(String::new()),
                    "Style" | "StyleMap" => {
                        id = attr(&e, "id");
                        style = Style::default();
                    }
                    "Data" | "SimpleData" => data_name = attr(&e, "name"),
                    _ => {}
                }
                stack.push(n);
                buf.clear();
            }
            Event::Text(t) => buf.push_str(&String::from_utf8_lossy(&t)),
            Event::CData(t) => buf.push_str(&String::from_utf8_lossy(&t)),
            Event::GeneralRef(t) => {
                buf.push_str(&entities(&format!("&{};", String::from_utf8_lossy(&t))))
            }
            Event::End(_) => {
                let Some(n) = stack.pop() else { continue };
                let parent = stack.last().map_or("", String::as_str);
                let text = buf.trim();
                match (n.as_str(), parent) {
                    ("name", "Placemark") => {
                        if let Some(c) = &mut cur {
                            c.0.name = plain(text);
                        }
                    }
                    ("name", "Folder") => {
                        if let Some(f) = folders.last_mut() {
                            *f = plain(text);
                        }
                    }
                    ("name", "Document") if layer.name.is_empty() => layer.name = plain(text),
                    ("description", "Placemark") => {
                        if let Some(c) = &mut cur {
                            c.0.text = format!("{}\n{}", plain(text), c.0.text);
                        }
                    }
                    ("value", "Data") | ("SimpleData", _) => {
                        if let Some(c) = cur.as_mut().filter(|_| useful(text)) {
                            c.0.text += &format!("{data_name}: {}\n", plain(text));
                        }
                    }
                    ("styleUrl", "Placemark") => {
                        if let Some(c) = &mut cur {
                            c.1 = text.trim_start_matches('#').to_string();
                        }
                    }
                    ("key", "Pair") => pair = text.to_string(),
                    ("styleUrl", "Pair") if pair != "highlight" => {
                        maps.insert(id.clone(), text.trim_start_matches('#').to_string());
                    }
                    ("href", "Icon") => style.href = Some(text.to_string()),
                    ("scale", "IconStyle") => style.scale = text.parse().ok(),
                    ("color", "LineStyle") => style.line = color(text),
                    ("width", "LineStyle") => style.width = text.parse().ok(),
                    ("color", "PolyStyle") => style.fill = color(text),
                    ("Style", "Placemark") => {
                        if let Some(c) = &mut cur {
                            c.2 = std::mem::take(&mut style);
                        }
                    }
                    ("Style", _) => {
                        styles.insert(id.clone(), std::mem::take(&mut style));
                    }
                    ("coordinates", g) => {
                        if let Some(c) = &mut cur {
                            let p = thin(coordinates(text));
                            match g {
                                "Point" => c.0.points.extend(p.first()),
                                _ if p.len() > 1 => c.0.lines.push(Path::new(p)),
                                _ => {}
                            }
                        }
                    }
                    ("Placemark", _) => {
                        if let Some(mut c) = cur.take() {
                            let f: Vec<&str> = folders
                                .iter()
                                .map(String::as_str)
                                .filter(|f| !f.is_empty())
                                .collect();
                            c.0.folder = f.join(" / ");
                            if !c.0.points.is_empty() || !c.0.lines.is_empty() {
                                found.push(c);
                            }
                        }
                    }
                    ("Folder", _) => {
                        folders.pop();
                    }
                    _ => {}
                }
                buf.clear();
            }
            _ => {}
        }
    }
    if !stack.is_empty() {
        return Err("the KML is cut short".into());
    }
    let mut icons: HashMap<String, Option<usize>> = HashMap::new();
    for (mut f, url, own) in found {
        let shared = styles
            .get(maps.get(&url).unwrap_or(&url))
            .cloned()
            .unwrap_or_default();
        if let Some(h) = own.href.or(shared.href) {
            f.icon = *icons.entry(h).or_insert_with_key(|h| {
                layer.icons.push(icon(h)?);
                Some(layer.icons.len() - 1)
            });
        }
        f.icon_scale = own.scale.or(shared.scale).unwrap_or(1.0);
        // areas aren't filled here: one with little or no outline has it in its fill colour
        let line = own.line.or(shared.line).filter(|c| c[3] > 0);
        let fill = own.fill.or(shared.fill).filter(|c| c[3] > 0);
        let line = line.filter(|c| c[3] >= 80 || fill.is_none());
        f.color = line.or(fill).unwrap_or([255, 200, 80, 255]);
        f.color[3] = f.color[3].max(150);
        f.width = own.width.or(shared.width).unwrap_or(1.5).clamp(1.0, 5.0);
        f.text = f.text.trim().chars().take(MAX_TEXT).collect();
        // ArcGIS repeats the name as the first line
        if let Some(rest) = f.text.strip_prefix(&format!("{}\n", f.name)) {
            f.text = rest.to_string();
        }
        f.text.shrink_to_fit();
        f.lower = format!("{}\n{}\n{}", f.name, f.folder, f.text).to_lowercase();
        layer.feats.push(f);
    }
    if layer.feats.is_empty() {
        return Err("no points, lines or areas in this file".into());
    }
    Ok(layer)
}

fn entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let end = rest.bytes().take(12).position(|b| b == b';');
        let c = end.and_then(|e| match &rest[1..e] {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            r => {
                let n = r.strip_prefix('#')?;
                let v = match n.strip_prefix(['x', 'X']) {
                    Some(h) => u32::from_str_radix(h, 16).ok()?,
                    None => n.parse().ok()?,
                };
                char::from_u32(v)
            }
        });
        match (c, end) {
            (Some(c), Some(e)) => {
                out.push(c);
                rest = &rest[e + 1..];
            }
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out + rest
}

/// Is this table value worth showing? ArcGIS fills empty ones with <Null>.
fn useful(v: &str) -> bool {
    !matches!(v.trim(), "" | "<Null>" | "&lt;Null&gt;")
}

/// ArcGIS's own bookkeeping, of no use to a reader.
fn internal(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    k == "objectid" || k == "fid" || k == "globalid" || k.starts_with("shape")
}

/// The text of an HTML description. Table rows become "name: value"; empty ones are left out.
fn plain(html: &str) -> String {
    fn flush(line: &mut String, out: &mut String) {
        let l = entities(line);
        let l = l.split_whitespace().collect::<Vec<_>>().join(" ");
        if useful(&l) {
            out.push_str(&l);
            out.push('\n');
        }
        line.clear();
    }
    if !html.contains('<') {
        return entities(html).trim().to_string();
    }
    let lower = html.to_ascii_lowercase(); // same length: ASCII only
    let (mut out, mut line) = (String::new(), String::new());
    let mut cells: Vec<String> = Vec::new();
    let mut i = 0;
    while let Some(k) = html[i..].find('<').map(|k| k + i) {
        line.push_str(&html[i..k]);
        let tag: &str = {
            let t = &lower[k + 1..];
            let n = t
                .bytes()
                .enumerate()
                .take_while(|&(j, b)| b.is_ascii_alphanumeric() || (j == 0 && b == b'/'))
                .count();
            &t[..n]
        };
        if tag.is_empty() {
            line.push('<'); // a bare "<"
            i = k + 1;
            continue;
        }
        if matches!(tag, "style" | "script" | "head") {
            let close = format!("</{tag}");
            let Some(e) = lower[k..].find(&close) else {
                break;
            };
            i = k + e + close.len();
        } else {
            i = k + 1;
        }
        i = html[i..].find('>').map_or(html.len(), |e| i + e + 1);
        match tag {
            "tr" => {
                flush(&mut line, &mut out);
                cells.clear();
            }
            "/td" | "/th" => cells.push(std::mem::take(&mut line)),
            "/tr" => {
                let c: Vec<&str> = cells.iter().map(|c| c.trim()).collect();
                line = match c[..] {
                    [k, v] if useful(k) && useful(v) && !internal(k) => format!("{k}: {v}"),
                    [_, _] => String::new(),
                    _ => c
                        .into_iter()
                        .filter(|c| useful(c))
                        .collect::<Vec<_>>()
                        .join(" "),
                };
                cells.clear();
                flush(&mut line, &mut out);
            }
            "br" | "p" | "div" | "table" | "/p" | "/div" | "li" | "/h1" | "/h2" | "/h3"
                if cells.is_empty() =>
            {
                flush(&mut line, &mut out)
            }
            "br" => line.push(' '),
            _ => {}
        }
    }
    line.push_str(&html[i.min(html.len())..]);
    flush(&mut line, &mut out);
    out.trim().to_string()
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::map::unproject;
    use std::io::Write;

    const KML: &str = r##"<?xml version="1.0"?><kml xmlns="http://www.opengis.net/kml/2.2"><Document>
      <name>Test &amp; more</name>
      <Style id="s"><IconStyle><scale>1.5</scale><Icon><href>i.png</href></Icon></IconStyle>
        <LineStyle><color>ff0000ff</color><width>3</width></LineStyle></Style>
      <StyleMap id="m"><Pair><key>normal</key><styleUrl>#s</styleUrl></Pair>
        <Pair><key>highlight</key><styleUrl>#none</styleUrl></Pair></StyleMap>
      <Folder><name>Sites</name>
      <Placemark><name>Water point</name><styleUrl>#m</styleUrl>
        <description><![CDATA[<html><head><style>td{x}</style></head><table><tr><td>Water point</td></tr>
          <tr><td><table><tr><td>OBJECTID</td><td>7</td></tr><tr><td>Status</td><td>OPEN &amp; free</td></tr><tr><td>Note</td><td>&lt;Null&gt;</td></tr></table></td></tr></table>]]></description>
        <Point><coordinates>-77.0353,38.8895,0</coordinates></Point></Placemark></Folder>
      <Placemark><name>Area</name><styleUrl>#s</styleUrl><ExtendedData><Data name="Size"><value>12 ha</value></Data></ExtendedData>
        <Polygon><outerBoundaryIs><LinearRing><coordinates>
        0,0 1,0 1,1 0,0</coordinates></LinearRing></outerBoundaryIs></Polygon></Placemark>
      <Placemark><name>Nowhere</name></Placemark>
      </Document></kml>"##;

    /// A zip archive with one deflated file.
    pub fn kmz(name: &str, body: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::DeflateEncoder::new(Vec::new(), Default::default());
        e.write_all(body).unwrap();
        let z = e.finish().unwrap();
        let mut common = vec![20, 0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        common.extend((z.len() as u32).to_le_bytes());
        common.extend((body.len() as u32).to_le_bytes());
        common.extend((name.len() as u16).to_le_bytes());
        common.extend([0, 0]);
        let mut d = b"PK\x03\x04".to_vec();
        d.extend(&common);
        d.extend(name.as_bytes());
        d.extend(&z);
        let dir = d.len() as u32;
        d.extend(b"PK\x01\x02\x14\0");
        d.extend(&common);
        d.extend([0; 14]);
        d.extend(name.as_bytes());
        let size = d.len() as u32 - dir;
        d.extend(b"PK\x05\x06\0\0\0\0\x01\0\x01\0");
        d.extend(size.to_le_bytes());
        d.extend(dir.to_le_bytes());
        d.extend([0, 0]);
        d
    }

    fn check(l: &Layer) {
        assert_eq!(l.name, "Test & more");
        assert_eq!(l.feats.len(), 2);
        let f = &l.feats[0];
        assert_eq!(
            (f.name.as_str(), f.folder.as_str()),
            ("Water point", "Sites")
        );
        assert_eq!(f.text, "Status: OPEN & free");
        assert_eq!(f.icon_scale, 1.5);
        let p = unproject(f.points[0]);
        assert!((p.lat - 38.8895).abs() < 1e-6 && (p.lon + 77.0353).abs() < 1e-6);
        let a = &l.feats[1];
        assert_eq!(
            (a.lines[0].pts.len(), a.color, a.width),
            (4, [255, 0, 0, 255], 3.0)
        );
        assert_eq!(a.text, "Size: 12 ha");
    }

    #[test]
    fn kml_and_kmz() {
        check(&open(KML.as_bytes()).unwrap());
        let z = kmz("doc.kml", KML.as_bytes());
        check(&open(&z).unwrap());
        // damaged files are refused, never a crash
        for n in 0..z.len() {
            let _ = open(&z[..n]);
            let mut bad = z.clone();
            bad[n] ^= 0x55;
            let _ = open(&bad);
        }
        for s in ["", "hello", "<kml></kml>", &KML[..KML.len() - 30]] {
            assert!(open(s.as_bytes()).is_err(), "{s}");
        }
    }

    #[test]
    fn unpacking_is_limited() {
        let z = kmz("a.kml", &vec![b' '; 100_000]);
        let f = &zip_files(&z).unwrap()[0];
        assert!(unzip(&z, f, 1000).unwrap_err().contains("too large"));
        assert_eq!(unzip(&z, f, 100_000).unwrap().len(), 100_000);
    }

    #[test]
    fn long_files_are_given_up() {
        let mut c = Capped {
            from: &[0u8; 100][..],
            left: 99,
        };
        assert!(c.read_to_end(&mut Vec::new()).is_err());
        c = Capped {
            from: &[0u8; 100][..],
            left: 100,
        };
        assert_eq!(c.read_to_end(&mut Vec::new()).unwrap(), 100);
    }

    #[test]
    fn faint_outlines_take_the_fill_colour() {
        let colour = |line: &str, fill: &str| {
            let k = format!(
                "<kml><Placemark><Style><LineStyle><color>{line}</color></LineStyle><PolyStyle>\
                 <color>{fill}</color></PolyStyle></Style><Polygon><coordinates>0,0 1,0 1,1</coordinates>\
                 </Polygon></Placemark></kml>"
            );
            open(k.as_bytes()).unwrap().feats[0].color
        };
        assert_eq!(colour("26ffffff", "ff00b111"), [0x11, 0xb1, 0, 255]);
        assert_eq!(colour("ffffffff", "ff00b111"), [255, 255, 255, 255]);
        assert_eq!(colour("26ffffff", "00000000"), [255, 255, 255, 150]);
    }

    #[test]
    fn html_to_text() {
        assert_eq!(plain("A &lt; B"), "A < B");
        assert_eq!(
            plain("one<br/>two <b>bold</b> 3 < 4"),
            "one\ntwo bold 3 < 4"
        );
        assert_eq!(plain("é<p>ü</p><unclosed"), "é\nü");
        assert_eq!(entities("&#65;&#x42;&bogus;&"), "AB&bogus;&");
    }

    /// Real files, if a folder of them is given: KMZ_DIR=... cargo test -- --ignored
    #[test]
    #[ignore]
    fn real_files() {
        for f in std::fs::read_dir(std::env::var("KMZ_DIR").unwrap()).unwrap() {
            let p = f.unwrap().path();
            let t = std::time::Instant::now();
            match open(&std::fs::read(&p).unwrap()) {
                Ok(l) => println!(
                    "{:?}: {:?}, {} features, {} with icons, {} icons, {:?}\n  {:?}",
                    p.file_name().unwrap(),
                    l.name,
                    l.feats.len(),
                    l.feats.iter().filter(|f| f.icon.is_some()).count(),
                    l.icons.len(),
                    t.elapsed(),
                    l.feats[0].text.chars().take(300).collect::<String>()
                ),
                Err(e) => println!("{:?}: {e}", p.file_name().unwrap()),
            }
        }
    }
}
