// SPDX-License-Identifier: GPL-3.0-or-later
//! A Winlink message: headers, the text and attachments (winlink.org/B2F, and what other Winlink
//! programs really send).

use super::md5::md5;

pub const MAX_SUBJECT: usize = 128;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Attachment {
    pub name: String,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Message {
    /// The message's number: up to 12 letters and digits.
    pub mid: String,
    /// When it was written, seconds since the Unix epoch.
    pub t: f64,
    pub from: String,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub subject: String,
    /// The text, lines ending in "\n".
    pub body: String,
    pub files: Vec<Attachment>,
    /// "Private", or what the sender's program put ("Position Report", ...).
    pub kind: String,
    /// The station whose mailbox it was written in.
    pub mbo: String,
}

/// An address as Winlink writes it: a callsign (or tactical address) in capitals, without
/// "@winlink.org"; Internet mail as "SMTP:name@example.com".
pub fn address(s: &str) -> Result<String, String> {
    let s = s.trim();
    let bad = || Err(format!("not a callsign or e-mail address: {s}"));
    let bare = match s.get(..5) {
        Some(p) if p.eq_ignore_ascii_case("smtp:") => &s[5..],
        _ => s,
    };
    if bare.is_empty()
        || bare.len() > 200
        || !bare.bytes().all(|b| b.is_ascii_graphic() && !b"<>,;:\"()[]\\".contains(&b))
    {
        return bad();
    }
    match bare.split_once('@') {
        Some((n, d)) if d.eq_ignore_ascii_case("winlink.org") => address(n),
        Some((n, d)) => {
            if n.is_empty() || d.contains('@') || !d.contains('.') || d.starts_with('.') || d.ends_with('.') {
                return bad();
            }
            Ok(format!("SMTP:{bare}"))
        }
        None if bare.len() <= 12 && bare.bytes().all(|b| b.is_ascii_alphanumeric() || b"-/".contains(&b)) => {
            Ok(bare.to_ascii_uppercase())
        }
        None => bad(),
    }
}

/// Addresses separated by commas, semicolons or spaces.
pub fn addresses(s: &str) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for a in s.split([',', ';', ' ', '\n']).filter(|a| !a.trim().is_empty()) {
        let a = address(a)?;
        if !out.contains(&a) {
            out.push(a);
        }
    }
    Ok(out)
}

/// Whether `s` can be a message number (they become file names here).
pub fn is_mid(s: &str) -> bool {
    (1..=12).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn new_mid(call: &str, t: f64, m: &Message) -> String {
    static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let sum = md5(format!("{t:.9}-{call}-{}-{n}-{}", std::process::id(), m.subject).as_bytes());
    let bits = u128::from_be_bytes(sum);
    (0..12)
        .map(|i| b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567"[(bits >> (123 - 5 * i)) as usize & 31] as char)
        .collect()
}

/// Days since 1970-01-01 to year, month, day, and back.
fn ymd(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let d = z.rem_euclid(146_097);
    let y = (d - d / 1460 + d / 36_524 - d / 146_096) / 365;
    let doy = d - (365 * y + y / 4 - y / 100);
    let m = (5 * doy + 2) / 153;
    let month = if m < 10 { m + 3 } else { m - 9 };
    (y + era * 400 + (month <= 2) as i64, month, doy - (153 * m + 2) / 5 + 1)
}
fn days(y: i64, m: i64, d: i64) -> i64 {
    let y = y - (m <= 2) as i64;
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// "2026/12/26 15:21", UTC.
pub fn date(t: f64) -> String {
    let m = (t / 60.0).floor() as i64;
    let (y, mo, d) = ymd(m.div_euclid(1440));
    let m = m.rem_euclid(1440);
    format!("{y:04}/{mo:02}/{d:02} {:02}:{:02}", m / 60, m % 60)
}

/// The dates Winlink programs write, and those of Internet mail.
pub fn parse_date(s: &str) -> Option<f64> {
    let make = |y: i64, mo: i64, d: i64, h: i64, mi: i64, s: i64| {
        ((1970..=9999).contains(&y)
            && (1..=12).contains(&mo)
            && (1..=31).contains(&d)
            && (0..24).contains(&h)
            && (0..60).contains(&mi)
            && (0..=60).contains(&s))
        .then(|| (days(y, mo, d) * 86_400 + h * 3600 + mi * 60 + s) as f64)
    };
    let s = s.trim();
    let nums: Vec<i64> = s
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|w| w.parse().ok())
        .collect();
    if s.len() == 14 && s.bytes().all(|b| b.is_ascii_digit()) {
        let n = |a: usize, b: usize| s[a..b].parse::<i64>().unwrap_or(-1);
        return make(n(0, 4), n(4, 6), n(6, 8), n(8, 10), n(10, 12), n(12, 14));
    }
    if s.get(..4).is_some_and(|y| y.bytes().all(|b| b.is_ascii_digit())) {
        let [y, mo, d, h, mi, ..] = nums[..] else { return None };
        return make(y, mo, d, h, mi, 0);
    }
    // "Fri, 30 Dec 2016 01:00:00 -0000"
    let w: Vec<&str> = s.split([' ', ',']).filter(|w| !w.is_empty()).collect();
    let i = w.iter().position(|w| w.as_bytes()[0].is_ascii_digit())?;
    let [d, mon, y, time, ref zone @ ..] = w[i..] else { return None };
    let mo = "JanFebMarAprMayJunJulAugSepOctNovDec"
        .find(mon.get(..3)?)
        .filter(|p| p % 3 == 0)? as i64
        / 3
        + 1;
    let y: i64 = y.parse().ok()?;
    let mut hms = time.split(':').map(|x| x.parse::<i64>().unwrap_or(-1));
    let t = make(
        if y < 100 { y + 2000 } else { y },
        mo,
        d.parse().ok()?,
        hms.next()?,
        hms.next()?,
        hms.next().unwrap_or(0),
    )?;
    let off = match zone.first().and_then(|z| z.parse::<i64>().ok()) {
        Some(z) => (z / 100 * 60 + z % 100) * 60,
        None => 0,
    };
    Some(t - off as f64)
}

/// ISO-8859-1, which Winlink's text is: common characters outside it become their nearest.
fn latin1(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\u{2018}' | '\u{2019}' => out.push(b'\''),
            '\u{201c}' | '\u{201d}' => out.push(b'"'),
            '\u{2010}'..='\u{2015}' => out.push(b'-'),
            '\u{2026}' => out.extend(b"..."),
            '\u{20ac}' => out.extend(b"EUR"),
            c => out.push(u8::try_from(c as u32).unwrap_or(b'?')),
        }
    }
    out
}

/// Text as received: UTF-8 if it is that, else ISO-8859-1.
fn text(b: &[u8]) -> String {
    match std::str::from_utf8(b) {
        Ok(s) => s.to_string(),
        Err(_) => b.iter().map(|&b| b as char).collect(),
    }
}

/// A header's text in ASCII: as it is, or as an RFC 2047 "encoded word".
fn encode_word(s: &str) -> String {
    let s: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let b = latin1(s.trim());
    if b.iter().all(|b| (b' '..=b'~').contains(b)) && !b.windows(2).any(|w| w == b"=?") {
        return b.iter().map(|&b| b as char).collect();
    }
    let mut out = String::from("=?ISO-8859-1?q?");
    for b in b {
        match b {
            b' ' => out.push('_'),
            b'=' | b'?' | b'_' | 0x7f.. => out.push_str(&format!("={b:02X}")),
            b => out.push(b as char),
        }
    }
    out + "?="
}

fn base64(s: &str) -> Option<Vec<u8>> {
    let (mut acc, mut n, mut out) = (0u32, 0, Vec::new());
    for b in s.bytes().filter(|&b| b != b'=') {
        let v = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
            .iter()
            .position(|&x| x == b)?;
        acc = (acc << 6 | v as u32) & 0xff_ffff;
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((acc >> n) as u8);
        }
    }
    Some(out)
}

fn decode_word(w: &str) -> Option<String> {
    let mut p = w.splitn(3, '?');
    let (set, how, data) = (p.next()?, p.next()?, p.next()?);
    let bytes = if how.eq_ignore_ascii_case("b") {
        base64(data)?
    } else {
        let d = data.as_bytes();
        let (mut out, mut i) = (Vec::new(), 0);
        while i < d.len() {
            match d[i] {
                b'_' => out.push(b' '),
                b'=' => {
                    let h = std::str::from_utf8(d.get(i + 1..i + 3)?).ok()?;
                    out.push(u8::from_str_radix(h, 16).ok()?);
                    i += 2;
                }
                b => out.push(b),
            }
            i += 1;
        }
        out
    };
    if set.eq_ignore_ascii_case("utf-8") {
        return Some(String::from_utf8_lossy(&bytes).into_owned());
    }
    Some(bytes.iter().map(|&b| b as char).collect())
}

/// A header as received, its encoded words read.
pub(super) fn decode_header(b: &[u8]) -> String {
    let s = text(b);
    let (mut out, mut rest) = (String::new(), s.as_str());
    let mut after_word = false;
    while let Some(i) = rest.find("=?") {
        // charset?q?data?=
        let word = rest[i + 2..].match_indices('?').nth(1).and_then(|(q, _)| {
            let start = i + 2 + q + 1;
            let end = start + rest[start..].find("?=")?;
            Some((decode_word(&rest[i + 2..end])?, end + 2))
        });
        let before = &rest[..i];
        match word {
            Some((w, end)) => {
                if !(after_word && before.trim().is_empty()) {
                    out.push_str(before);
                }
                out.push_str(&w);
                rest = &rest[end..];
                after_word = true;
            }
            None => {
                out.push_str(&rest[..i + 2]);
                rest = &rest[i + 2..];
                after_word = false;
            }
        }
    }
    out.push_str(rest);
    // nothing that could move a terminal's cursor or break a log line
    let out: String = out.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    out.trim().to_string()
}

impl Message {
    pub fn new(from: &str, to: Vec<String>, subject: &str, body: &str, t: f64) -> Message {
        let mut m = Message {
            t,
            from: from.to_ascii_uppercase(),
            to,
            subject: subject.trim().into(),
            body: body.into(),
            kind: "Private".into(),
            mbo: from.to_ascii_uppercase(),
            ..Message::default()
        };
        m.mid = new_mid(from, t, &m);
        m
    }

    /// What Winlink would refuse, as something to tell the operator.
    pub fn check(&self) -> Result<(), String> {
        if !is_mid(&self.mid) {
            return Err("the message has no proper number".into());
        }
        if self.from.is_empty() {
            return Err("your callsign is not set".into());
        }
        if self.to.is_empty() && self.cc.is_empty() {
            return Err("who is it to?".into());
        }
        if self.subject.trim().is_empty() {
            return Err("it needs a subject".into());
        }
        if encode_word(&self.subject).len() > MAX_SUBJECT {
            return Err(format!("the subject is longer than {MAX_SUBJECT} characters"));
        }
        if self.body.trim().is_empty() {
            return Err("it has no text".into());
        }
        for f in &self.files {
            if f.name.trim().is_empty() || encode_word(&f.name).len() > 255 {
                return Err("an attachment's name is empty or too long".into());
            }
        }
        Ok(())
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let one = encode_word;
        let body = latin1(&self.body.replace("\r\n", "\n").replace('\r', "\n").replace('\n', "\r\n"));
        let mut h = format!(
            "Mid: {}\r\nBody: {}\r\nContent-Transfer-Encoding: 8bit\r\n\
             Content-Type: text/plain; charset=ISO-8859-1\r\nDate: {}\r\n",
            one(&self.mid),
            body.len(),
            date(self.t)
        );
        let mut add = |k: &str, v: String| h.push_str(&format!("{k}: {v}\r\n"));
        for c in &self.cc {
            add("Cc", one(c));
        }
        for f in &self.files {
            add("File", format!("{} {}", f.data.len(), one(&f.name)));
        }
        add("From", one(&self.from));
        add("Mbo", one(&self.mbo));
        add("Subject", one(&self.subject));
        for t in &self.to {
            add("To", one(t));
        }
        add("Type", one(if self.kind.is_empty() { "Private" } else { &self.kind }));
        let mut out = h.into_bytes();
        out.extend(b"\r\n");
        out.extend(body);
        if !self.files.is_empty() {
            out.extend(b"\r\n");
        }
        for f in &self.files {
            out.extend(&f.data);
            out.extend(b"\r\n");
        }
        out
    }

    pub fn parse(data: &[u8]) -> Result<Message, String> {
        // some programs put blank lines first
        let start = data.iter().position(|b| !b.is_ascii_whitespace()).ok_or("empty message")?;
        let mut rest = &data[start..];
        let mut m = Message::default();
        let (mut body, mut files) = (0usize, Vec::new());
        let mut heads: Vec<(String, Vec<u8>)> = Vec::new();
        loop {
            let end = rest.iter().position(|&b| b == b'\n').ok_or("message has no end of headers")?;
            let line = rest[..end].strip_suffix(b"\r").unwrap_or(&rest[..end]);
            rest = &rest[end + 1..];
            if line.is_empty() {
                break;
            }
            if line[0] == b' ' || line[0] == b'\t' {
                let last = heads.last_mut().ok_or("message has no headers")?;
                last.1.push(b' ');
                last.1.extend(line.trim_ascii());
                continue;
            }
            let c = line.iter().position(|&b| b == b':').ok_or("message has a line that is no header")?;
            heads.push((text(&line[..c]).to_ascii_lowercase(), line[c + 1..].trim_ascii().to_vec()));
        }
        for (k, v) in heads {
            let s = decode_header(&v);
            match k.as_str() {
                "mid" => m.mid = s,
                "date" => m.t = parse_date(&s).unwrap_or(0.0),
                "from" => m.from = address(&s).unwrap_or(s),
                "to" => m.to.push(address(&s).unwrap_or(s)),
                "cc" => m.cc.push(address(&s).unwrap_or(s)),
                "subject" => m.subject = s,
                "type" => m.kind = s,
                "mbo" => m.mbo = s,
                "body" => body = s.parse().map_err(|_| "message with a bad length")?,
                "file" => {
                    let (n, name) = s.split_once(' ').ok_or("attachment without a name")?;
                    let n: usize = n.parse().map_err(|_| "attachment with a bad length")?;
                    files.push((n, name.trim().to_string()));
                }
                _ => {}
            }
        }
        if !is_mid(&m.mid) {
            return Err("message without a proper number".into());
        }
        let mut take = |n: usize| -> Result<&[u8], String> {
            if n > rest.len() {
                return Err("message cut short".into());
            }
            let (part, after) = rest.split_at(n);
            rest = after.strip_prefix(b"\r\n").unwrap_or(after);
            Ok(part)
        };
        m.body = text(take(body)?)
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .chars()
            .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
            .collect();
        for (n, name) in files {
            m.files.push(Attachment { name, data: take(n)?.to_vec() });
        }
        Ok(m)
    }
}

/// A received attachment's name, safe to save under: no folders, nothing hidden or reserved.
pub fn safe_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let s: String = base
        .chars()
        .map(|c| if c.is_control() || "<>:\"|?*".contains(c) { '_' } else { c })
        .take(120)
        .collect();
    let s = s.trim().trim_start_matches('.').trim_end_matches(['.', ' ']);
    let stem = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str())
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")));
    match s {
        "" => "attachment".into(),
        s if reserved => format!("_{s}"),
        s => s.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Message {
        let to = addresses("w1aw@winlink.org, someone@example.com").unwrap();
        let mut m = Message::new("n0call", to, "Blåbær = good?", "Line one\nÆØÅ — “two”\n", 1_483_059_600.0);
        m.cc = addresses("k2abc").unwrap();
        m.files = vec![
            Attachment { name: "æøå 1.txt".into(), data: b"\r\n\0\xff".to_vec() },
            Attachment { name: "empty.bin".into(), data: vec![] },
        ];
        m
    }

    #[test]
    fn there_and_back() {
        let m = sample();
        m.check().unwrap();
        let b = m.to_bytes();
        let head = &b[..b.windows(4).position(|w| w == b"\r\n\r\n").unwrap()];
        assert!(head.is_ascii());
        let mut back = Message::parse(&b).unwrap();
        assert_eq!(back.body, "Line one\nÆØÅ - \"two\"\n");
        back.body = m.body.clone();
        assert_eq!(back, m);
        assert_eq!(m.to, ["W1AW", "SMTP:someone@example.com"]);
        // blank lines in front, as some gateways put
        assert!(Message::parse(&[b"\r\n\r\n\t ", &b[..]].concat()).is_ok());
    }

    #[test]
    fn a_header_cannot_be_smuggled_in() {
        let mut m = sample();
        m.subject = "Hi\r\nTo: K9XYZ".into();
        let b = Message::parse(&m.to_bytes()).unwrap();
        assert_eq!(b.to, m.to);
        assert!(address("K9XYZ\r\nCc: A1A").is_err());
    }

    #[test]
    fn bad_messages_are_refused() {
        for s in ["", "\r\n\r\nfoobar", "Mid: ABC\r\nBody: 9\r\n\r\nshort", "Mid: ../../x\r\n\r\n", "Mid: A\r\nBody: -1\r\n\r\n"] {
            assert!(Message::parse(s.as_bytes()).is_err(), "{s:?}");
        }
        let b = sample().to_bytes();
        for i in 0..b.len() {
            let _ = Message::parse(&b[..i]);
        }
    }

    #[test]
    fn control_codes_are_taken_out() {
        let t = b"Mid: A1\r\nSubject: =?utf-8?q?x=1B[2J=0Ay?=\r\nBody: 9\r\n\r\na\x1b[2J\tb\r\n";
        let m = Message::parse(t).unwrap();
        assert_eq!((m.subject.as_str(), m.body.as_str()), ("x [2J y", "a[2J\tb\n"));
    }

    #[test]
    fn dates_in_every_layout() {
        for s in [
            "2016/12/30 01:00",
            "2016.12.30 01:00",
            "2016-12-30 01:00",
            "20161230010000",
            "Fri, 30 Dec 2016 01:00:00 -0000",
            "Fri, 30 Dec 2016 01:00:00 GMT",
            "30 Dec 16 02:00 +0100",
        ] {
            assert_eq!(parse_date(s), Some(1_483_059_600.0), "{s}");
        }
        for s in ["", "yesterday", "2016/13/30 01:00", "1", "Fri,", "30 é"] {
            assert_eq!(parse_date(s), None, "{s}");
        }
        assert_eq!(date(1_483_059_600.0), "2016/12/30 01:00");
        for d in (0..40_000).step_by(17) {
            let t = d as f64 * 86_400.0;
            assert_eq!(parse_date(&date(t)), Some(t));
        }
    }

    #[test]
    fn addresses_as_typed() {
        assert_eq!(address("la5nta@WINLINK.org").unwrap(), "LA5NTA");
        assert_eq!(address("SMTP:a@b.no").unwrap(), "SMTP:a@b.no");
        for s in ["", "a b", "a@b", "a@b@c.d", "@x.y", "TOOLONGFORACALLSIGN", "smtp:"] {
            assert!(address(s).is_err(), "{s}");
        }
    }

    #[test]
    fn headers_from_other_programs() {
        assert_eq!(decode_header("æøå.txt".as_bytes()), "æøå.txt");
        assert_eq!(decode_header(b"\xE6\xF8\xE5.txt"), "æøå.txt");
        assert_eq!(decode_header(b"=?utf-8?B?w6bDuMOl?= =?ISO-8859-1?q?=E6_x?= y"), "æøåæ x y");
        assert_eq!(decode_header(b"2 =? 3 =?a?b"), "2 =? 3 =?a?b");
    }

    #[test]
    fn attachment_names_cannot_escape() {
        assert_eq!(safe_name("../../.ssh/config"), "config");
        assert_eq!(safe_name("C:\\x\\con.txt"), "_con.txt");
        assert_eq!(safe_name("..."), "attachment");
        assert_eq!(safe_name("a<b>.txt"), "a_b_.txt");
    }
}
