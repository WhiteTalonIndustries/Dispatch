// SPDX-License-Identifier: GPL-3.0-or-later
//! FT8/FT4 77-bit messages (the WSJT-X "77-bit protocol"), ported from ft8_lib's message.c
//! (MIT, Karlis Goba; see LICENSE-ft8_lib). Handles standard messages (i3 = 1, 2), messages with a
//! nonstandard callsign (i3 = 4), free text (0.0) and telemetry (0.5). Other types decode to a
//! bracketed type tag.

use std::collections::HashMap;

const MAX22: u32 = 4_194_304;
const NTOKENS: u32 = 2_063_592;
const MAXGRID4: u16 = 32_400;

/// 77 message bits in 10 bytes, MSB first (the last 3 bits of byte 9 are unused).
pub type Payload = [u8; 10];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Table {
    Full,               // " 0-9A-Z+-./?"
    AlphanumSpaceSlash, // " 0-9A-Z/"
    AlphanumSpace,      // " 0-9A-Z"
    LettersSpace,       // " A-Z"
    Alphanum,           // "0-9A-Z"
    Numeric,            // "0-9"
}

fn has_space(t: Table) -> bool {
    !matches!(t, Table::Alphanum | Table::Numeric)
}

fn nchar(c: char, t: Table) -> Option<u32> {
    let mut n = 0;
    if has_space(t) {
        if c == ' ' {
            return Some(0);
        }
        n += 1;
    }
    if t != Table::LettersSpace {
        if c.is_ascii_digit() {
            return Some(n + (c as u32 - '0' as u32));
        }
        n += 10;
    }
    if t != Table::Numeric {
        if c.is_ascii_uppercase() {
            return Some(n + (c as u32 - 'A' as u32));
        }
        n += 26;
    }
    match t {
        Table::Full => "+-./?".find(c).map(|i| n + i as u32),
        Table::AlphanumSpaceSlash => (c == '/').then_some(n),
        _ => None,
    }
}

fn charn(mut c: u32, t: Table) -> char {
    if has_space(t) {
        if c == 0 {
            return ' ';
        }
        c -= 1;
    }
    if t != Table::LettersSpace {
        if c < 10 {
            return (b'0' + c as u8) as char;
        }
        c -= 10;
    }
    if t != Table::Numeric {
        if c < 26 {
            return (b'A' + c as u8) as char;
        }
        c -= 26;
    }
    match t {
        Table::Full if c < 5 => "+-./?".as_bytes()[c as usize] as char,
        Table::AlphanumSpaceSlash if c == 0 => '/',
        _ => '_',
    }
}

/// Callsigns heard, by their 22-bit hash, so that hashed calls (shown `<...>`) can be filled in.
#[derive(Default, Clone, Debug)]
pub struct CallHash {
    by22: HashMap<u32, String>,
}

impl CallHash {
    pub fn new() -> CallHash {
        CallHash::default()
    }

    /// The 22-bit hash of a callsign (up to 11 characters of " 0-9A-Z/").
    pub fn hash22(call: &str) -> Option<u32> {
        let mut n58: u64 = 0;
        let mut i = 0;
        for c in call.chars().take(11) {
            n58 = 38 * n58 + nchar(c, Table::AlphanumSpaceSlash)? as u64;
            i += 1;
        }
        while i < 11 {
            n58 *= 38;
            i += 1;
        }
        Some(((47_055_833_459u64.wrapping_mul(n58)) >> (64 - 22)) as u32 & 0x3F_FFFF)
    }

    pub fn save(&mut self, call: &str) -> Option<u32> {
        let h = Self::hash22(call)?;
        self.by22.insert(h, call.to_string());
        Some(h)
    }

    /// Look up by a 22-, 12- or 10-bit hash.
    fn lookup(&self, bits: u32, h: u32) -> String {
        let shift = 22 - bits;
        self.by22
            .iter()
            .find(|(k, _)| *k >> shift == h)
            .map(|(_, c)| format!("<{c}>"))
            .unwrap_or_else(|| "<...>".into())
    }
}

fn is_digit(c: Option<char>) -> bool {
    c.map(|c| c.is_ascii_digit()).unwrap_or(false)
}

fn pack_basecall(call: &str) -> Option<u32> {
    let cs: Vec<char> = call.chars().collect();
    let len = cs.len();
    if len <= 2 {
        return None;
    }
    let mut c6 = [' '; 6];
    if call.starts_with("3DA0") && len > 4 && len <= 7 {
        c6[..3].copy_from_slice(&['3', 'D', '0']);
        c6[3..3 + len - 4].copy_from_slice(&cs[4..]);
    } else if call.starts_with("3X") && cs[2].is_ascii_uppercase() && len <= 7 {
        c6[0] = 'Q';
        c6[1..len - 1].copy_from_slice(&cs[2..]);
    } else if is_digit(cs.get(2).copied()) && len <= 6 {
        c6[..len].copy_from_slice(&cs);
    } else if is_digit(cs.get(1).copied()) && len <= 5 {
        c6[1..1 + len].copy_from_slice(&cs);
    }
    let i0 = nchar(c6[0], Table::AlphanumSpace)?;
    let i1 = nchar(c6[1], Table::Alphanum)?;
    let i2 = nchar(c6[2], Table::Numeric)?;
    let i3 = nchar(c6[3], Table::LettersSpace)?;
    let i4 = nchar(c6[4], Table::LettersSpace)?;
    let i5 = nchar(c6[5], Table::LettersSpace)?;
    Some(((((i0 * 36 + i1) * 10 + i2) * 27 + i3) * 27 + i4) * 27 + i5)
}

/// "CQ nnn" -> nnn, "CQ a[bcd]" -> 1000 + m; else None. `s` starts with "CQ ".
fn parse_cq_modifier(s: &str) -> Option<u32> {
    let (mut nnum, mut nlet, mut m) = (0, 0, 0u32);
    for c in s.chars().skip(3).take(5) {
        if c == ' ' {
            break;
        } else if c.is_ascii_digit() {
            nnum += 1;
        } else if c.is_ascii_uppercase() {
            nlet += 1;
            m = 27 * m + (c as u32 - 'A' as u32 + 1);
        } else {
            return None;
        }
    }
    if nnum == 3 && nlet == 0 {
        s[3..6].parse().ok()
    } else if nnum == 0 && nlet <= 4 {
        Some(1000 + m)
    } else {
        None
    }
}

fn pack28(call: &str, h: &mut CallHash) -> Option<(u32, u8)> {
    match call {
        "DE" => return Some((0, 0)),
        "QRZ" => return Some((1, 0)),
        "CQ" => return Some((2, 0)),
        _ => {}
    }
    let len = call.len();
    if call.starts_with("CQ ") && len < 8 {
        return parse_cq_modifier(call).map(|v| (3 + v, 0));
    }
    let (ip, base) = if call.ends_with("/P") || call.ends_with("/R") {
        (1, &call[..len - 2])
    } else {
        (0, call)
    };
    if let Some(n) = pack_basecall(base) {
        h.save(call)?;
        return Some((NTOKENS + MAX22 + n, ip));
    }
    if (3..=11).contains(&len) {
        let n22 = h.save(call)?;
        return Some((NTOKENS + n22, 0));
    }
    None
}

fn unpack28(n28: u32, ip: u8, i3: u8, h: &mut CallHash) -> Option<String> {
    if n28 < NTOKENS {
        return match n28 {
            0 => Some("DE".into()),
            1 => Some("QRZ".into()),
            2 => Some("CQ".into()),
            3..=1002 => Some(format!("CQ {:03}", n28 - 3)),
            1003..=532_443 => {
                let mut n = n28 - 1003;
                let mut a = [' '; 4];
                for i in (0..4).rev() {
                    a[i] = charn(n % 27, Table::LettersSpace);
                    n /= 27;
                }
                Some(format!("CQ {}", a.iter().collect::<String>().trim_start()))
            }
            _ => None,
        };
    }
    let n28 = n28 - NTOKENS;
    if n28 < MAX22 {
        return Some(h.lookup(22, n28));
    }
    let mut n = n28 - MAX22;
    let mut c = [' '; 6];
    c[5] = charn(n % 27, Table::LettersSpace);
    n /= 27;
    c[4] = charn(n % 27, Table::LettersSpace);
    n /= 27;
    c[3] = charn(n % 27, Table::LettersSpace);
    n /= 27;
    c[2] = charn(n % 10, Table::Numeric);
    n /= 10;
    c[1] = charn(n % 36, Table::Alphanum);
    n /= 36;
    c[0] = charn(n % 37, Table::AlphanumSpace);
    let s: String = c.iter().collect();
    let mut r = if s.starts_with("3D0") && c[3] != ' ' {
        format!("3DA0{}", s[3..].trim())
    } else if c[0] == 'Q' && c[1].is_ascii_uppercase() {
        format!("3X{}", s[1..].trim())
    } else {
        s.trim().to_string()
    };
    if r.len() < 3 {
        return None;
    }
    if ip != 0 {
        match i3 {
            1 => r.push_str("/R"),
            2 => r.push_str("/P"),
            _ => return None,
        }
    }
    h.save(&r);
    Some(r)
}

fn packgrid(g: &str) -> u16 {
    if g.is_empty() {
        return MAXGRID4 + 1;
    }
    match g {
        "RRR" => return MAXGRID4 + 2,
        "RR73" => return MAXGRID4 + 3,
        "73" => return MAXGRID4 + 4,
        _ => {}
    }
    let b: Vec<char> = g.chars().collect();
    if b.len() == 4
        && ('A'..='R').contains(&b[0])
        && ('A'..='R').contains(&b[1])
        && b[2].is_ascii_digit()
        && b[3].is_ascii_digit()
    {
        return (((b[0] as u16 - 65) * 18 + (b[1] as u16 - 65)) * 10 + (b[2] as u16 - 48)) * 10
            + (b[3] as u16 - 48);
    }
    let (r, rest) = match g.strip_prefix('R') {
        Some(rest) => (true, rest),
        None => (false, g),
    };
    let dd: i32 = rest.trim_start_matches('+').parse().unwrap_or(0);
    let irpt = (35 + dd.clamp(-30, 99)) as u16;
    (MAXGRID4 + irpt) | if r { 0x8000 } else { 0 }
}

fn unpackgrid(ig: u16, ir: u8) -> String {
    if ig <= MAXGRID4 {
        let mut n = ig;
        let d3 = n % 10;
        n /= 10;
        let d2 = n % 10;
        n /= 10;
        let l1 = (b'A' + (n % 18) as u8) as char;
        n /= 18;
        let l0 = (b'A' + (n % 18) as u8) as char;
        let g = format!("{l0}{l1}{d2}{d3}");
        return if ir > 0 { format!("R {g}") } else { g };
    }
    match ig - MAXGRID4 {
        1 => String::new(),
        2 => "RRR".into(),
        3 => "RR73".into(),
        4 => "73".into(),
        irpt => {
            let v = irpt as i32 - 35;
            format!(
                "{}{}{:02}",
                if ir > 0 { "R" } else { "" },
                if v < 0 { '-' } else { '+' },
                v.abs()
            )
        }
    }
}

fn put_bits(p: &mut Payload, start: usize, n: usize, v: u64) {
    for i in 0..n {
        let bit = (v >> (n - 1 - i)) & 1;
        let k = start + i;
        if bit == 1 {
            p[k / 8] |= 0x80 >> (k % 8);
        } else {
            p[k / 8] &= !(0x80 >> (k % 8));
        }
    }
}

fn get_bits(p: &Payload, start: usize, n: usize) -> u64 {
    (0..n).fold(0u64, |v, i| {
        let k = start + i;
        (v << 1) | ((p[k / 8] >> (7 - k % 8)) & 1) as u64
    })
}

/// Pack a message as WSJT-X would, trying standard, nonstandard-call and free-text forms.
pub fn pack(text: &str, h: &mut CallHash) -> Result<Payload, String> {
    let text = text.trim().to_ascii_uppercase();
    let toks: Vec<&str> = text.split_whitespace().collect();
    // "CQ nnn" / "CQ a[bcd]" is one field
    let (to, rest): (String, &[&str]) = if toks.len() >= 3
        && toks[0] == "CQ"
        && parse_cq_modifier(&format!("CQ {}", toks[1])).is_some()
        && toks[1].len() <= 4
    {
        (format!("CQ {}", toks[1]), &toks[2..])
    } else if !toks.is_empty() {
        (toks[0].to_string(), &toks[1..])
    } else {
        return Err("empty message".into());
    };
    if !rest.is_empty() && rest.len() <= 2 {
        let de = rest[0];
        let extra = rest.get(1).copied().unwrap_or("");
        if let Some(p) = pack_std(&to, de, extra, h) {
            return Ok(p);
        }
        if let Some(p) = pack_nonstd(&to, de, extra, h) {
            return Ok(p);
        }
    }
    pack_free(&text)
}

fn pack_std(to: &str, de: &str, extra: &str, h: &mut CallHash) -> Option<Payload> {
    let (n28a, ipa) = pack28(to, h)?;
    let (n28b, ipb) = pack28(de, h)?;
    let mut i3 = 1u8;
    if to.ends_with("/P") || de.ends_with("/P") {
        i3 = 2;
        if to.ends_with("/R") || de.ends_with("/R") {
            return None;
        }
    }
    let icq = to == "CQ" || to.starts_with("CQ ");
    if let Some(k) = de.find('/') {
        let sfx = &de[k..];
        if k >= 2 && icq && sfx != "/P" && sfx != "/R" {
            return None;
        }
    }
    // a slash anywhere else means a nonstandard call: a hashed n28 would lose it
    if (to.contains('/') && !to.ends_with("/P") && !to.ends_with("/R"))
        || (de.contains('/') && !de.ends_with("/P") && !de.ends_with("/R"))
    {
        return None;
    }
    let hashed = NTOKENS..NTOKENS + MAX22;
    if hashed.contains(&n28a) || hashed.contains(&n28b) {
        return None; // a hashed call: use the nonstandard form so the call is sent in full
    }
    let g = packgrid(extra);
    if g & 0x7fff == MAXGRID4 + 1 && !extra.is_empty() {
        return None;
    }
    let mut p = [0u8; 10];
    put_bits(&mut p, 0, 28, n28a as u64);
    put_bits(&mut p, 28, 1, ipa as u64);
    put_bits(&mut p, 29, 28, n28b as u64);
    put_bits(&mut p, 57, 1, ipb as u64);
    put_bits(&mut p, 58, 1, (g >> 15) as u64);
    put_bits(&mut p, 59, 15, (g & 0x7fff) as u64);
    put_bits(&mut p, 74, 3, i3 as u64);
    Some(p)
}

fn pack58(call: &str, h: &mut CallHash) -> Option<u64> {
    let c = call.trim_start_matches('<').trim_end_matches('>');
    if c.is_empty() || c.len() > 11 {
        return None;
    }
    let mut n = 0u64;
    for ch in c.chars() {
        n = n * 38 + nchar(ch, Table::AlphanumSpaceSlash)? as u64;
    }
    h.save(c)?;
    Some(n)
}

/// A token that can be a callsign: 3-11 characters with at least one letter and one digit.
fn looks_like_call(c: &str) -> bool {
    let c = c.trim_start_matches('<').trim_end_matches('>');
    (3..=11).contains(&c.len())
        && c.chars().any(|x| x.is_ascii_digit())
        && c.chars().any(|x| x.is_ascii_uppercase())
}

fn pack_nonstd(to: &str, de: &str, extra: &str, h: &mut CallHash) -> Option<Payload> {
    let icq = to == "CQ" || to.starts_with("CQ ");
    if !icq && !looks_like_call(to) || !looks_like_call(de) {
        return None;
    }
    let (n12, n58, iflip) = if icq {
        (0u64, pack58(de, h)?, 0u64)
    } else {
        let iflip = (de.starts_with('<') && de.ends_with('>')) as u64;
        let (c12, c58) = if iflip == 0 { (to, de) } else { (de, to) };
        let n22 = h.save(c12.trim_start_matches('<').trim_end_matches('>'))?;
        ((n22 >> 10) as u64, pack58(c58, h)?, iflip)
    };
    let nrpt = if icq {
        0
    } else {
        match extra {
            "RRR" => 1,
            "RR73" => 2,
            "73" => 3,
            "" => 0,
            _ => return None,
        }
    };
    let mut p = [0u8; 10];
    put_bits(&mut p, 0, 12, n12);
    put_bits(&mut p, 12, 58, n58);
    put_bits(&mut p, 70, 1, iflip);
    put_bits(&mut p, 71, 2, nrpt);
    put_bits(&mut p, 73, 1, icq as u64);
    put_bits(&mut p, 74, 3, 4);
    Some(p)
}

fn pack_free(text: &str) -> Result<Payload, String> {
    if text.len() > 13 {
        return Err(format!("free text is limited to 13 characters: '{text}'"));
    }
    // 71-bit integer, base 42, in 9 bytes
    let mut b = [0u8; 9];
    for c in format!("{text:<13}").chars() {
        let cid = nchar(c, Table::Full).ok_or(format!("character '{c}' cannot be sent in FT8"))?;
        let mut rem = cid;
        for v in b.iter_mut().rev() {
            rem += *v as u32 * 42;
            *v = (rem & 0xff) as u8;
            rem >>= 8;
        }
    }
    let mut p = [0u8; 10];
    let mut carry = 0u8;
    for i in (0..9).rev() {
        p[i] = (b[i] << 1) | (carry >> 7);
        carry = b[i] & 0x80;
    }
    p[9] = 0;
    Ok(p)
}

/// i3 and n3 of a payload.
pub fn kind(p: &Payload) -> (u8, u8) {
    (get_bits(p, 74, 3) as u8, get_bits(p, 71, 3) as u8)
}

/// Unpack a payload to text, recording the callsigns it carries in `h`.
pub fn unpack(p: &Payload, h: &mut CallHash) -> Option<String> {
    let (i3, n3) = kind(p);
    match i3 {
        1 | 2 => {
            let a = unpack28(get_bits(p, 0, 28) as u32, get_bits(p, 28, 1) as u8, i3, h)?;
            let b = unpack28(get_bits(p, 29, 28) as u32, get_bits(p, 57, 1) as u8, i3, h)?;
            let g = unpackgrid(get_bits(p, 59, 15) as u16, get_bits(p, 58, 1) as u8);
            Some(if g.is_empty() {
                format!("{a} {b}")
            } else {
                format!("{a} {b} {g}")
            })
        }
        4 => {
            let n12 = get_bits(p, 0, 12) as u32;
            let mut n58 = get_bits(p, 12, 58);
            let iflip = get_bits(p, 70, 1);
            let nrpt = get_bits(p, 71, 2);
            let icq = get_bits(p, 73, 1);
            let mut c = [' '; 11];
            for i in (0..11).rev() {
                c[i] = charn((n58 % 38) as u32, Table::AlphanumSpaceSlash);
                n58 /= 38;
            }
            let full = c.iter().collect::<String>().trim().to_string();
            if full.len() >= 3 {
                h.save(&full);
            }
            let hashed = h.lookup(12, n12);
            let (c1, c2) = if iflip == 1 {
                (full, hashed)
            } else {
                (hashed, full)
            };
            if icq == 1 {
                return Some(format!("CQ {c2}"));
            }
            let x = ["", " RRR", " RR73", " 73"][nrpt as usize];
            Some(format!("{c1} {c2}{x}"))
        }
        0 if n3 == 0 || n3 == 5 => {
            let mut b = [0u8; 9];
            let mut carry = 0u8;
            for (i, v) in b.iter_mut().enumerate() {
                *v = (carry << 7) | (p[i] >> 1);
                carry = p[i] & 1;
            }
            if n3 == 5 {
                return Some(b.iter().map(|v| format!("{v:02X}")).collect());
            }
            let mut c = [' '; 13];
            for i in (0..13).rev() {
                let mut rem = 0u32;
                for v in b.iter_mut() {
                    rem = (rem << 8) | *v as u32;
                    *v = (rem / 42) as u8;
                    rem %= 42;
                }
                c[i] = charn(rem, Table::Full);
            }
            Some(c.iter().collect::<String>().trim().to_string())
        }
        _ => Some(format!("[message type {i3}.{n3}]")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rt(s: &str) -> String {
        let mut h = CallHash::new();
        let p = pack(s, &mut h).unwrap();
        unpack(&p, &mut CallHash::new()).unwrap()
    }

    #[test]
    fn round_trips() {
        for s in [
            "CQ KQ4TGD FM16",
            "CQ DX R6WA LN32",
            "CQ POTA W1AW FN31",
            "CQ 123 W1AW",
            "W1AW KQ4TGD -12",
            "W1AW KQ4TGD R+05",
            "KQ4TGD W1AW RR73",
            "KQ4TGD W1AW 73",
            "OH3NIV ZS6S RRR",
            "PA3EPP SP8NFO KN09",
            "W1AW/R KQ4TGD FM16",
            "G4ABC/P PA9XYZ JO22",
            "HELLO WORLD",
            "TNX 73 GL",
        ] {
            assert_eq!(rt(s), s, "{s}");
        }
    }

    #[test]
    fn nonstandard_calls_use_the_hash() {
        let mut h = CallHash::new();
        let p = pack("CQ PJ4/K1ABC", &mut h).unwrap();
        assert_eq!(kind(&p).0, 4);
        assert_eq!(unpack(&p, &mut CallHash::new()).unwrap(), "CQ PJ4/K1ABC");
        let p = pack("W1AW PJ4/K1ABC RR73", &mut h).unwrap();
        // the receiver has not heard W1AW yet: hashed
        assert_eq!(
            unpack(&p, &mut CallHash::new()).unwrap(),
            "<...> PJ4/K1ABC RR73"
        );
        let mut rx = CallHash::new();
        rx.save("W1AW");
        assert_eq!(unpack(&p, &mut rx).unwrap(), "<W1AW> PJ4/K1ABC RR73");
    }

    #[test]
    fn free_text_limits() {
        assert!(pack("THIS IS TOO LONG FOR FT8 FREE TEXT", &mut CallHash::new()).is_err());
    }
}
