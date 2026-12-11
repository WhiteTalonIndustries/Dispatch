// SPDX-License-Identifier: GPL-3.0-or-later
//! JS8 frames: 12 characters of a 64-letter alphabet (72 bits) plus a 3-bit transmission type.
//! Ported from JS8Call's varicode.cpp and jsc.cpp (GPL-3.0-or-later, Jordan Sherer KN4CRD and
//! contributors). Frame kinds: heartbeat/CQ, compound, compound directed, directed command, and
//! data (current "fast data", JSC-compressed, and legacy Huffman/JSC).

use super::tables::{BASECALLS, HUFF, JSC_PREFIX};
use std::sync::OnceLock;

/// The 64-letter frame alphabet.
pub const ALPHABET: &[u8; 64] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz-+";
const ALNUM: &[u8; 39] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ /@";
const NBASECALL: u32 = 37 * 36 * 10 * 27 * 27 * 27;
const NBASEGRID: u16 = 180 * 180;
const NUSERGRID: u16 = NBASEGRID + 10;
const NMAXGRID: u16 = (1 << 15) - 1;

/// Transmission type bits (the 3 bits beside the 72).
pub const TYPE_FIRST: u8 = 1;
pub const TYPE_LAST: u8 = 2;
pub const TYPE_DATA: u8 = 4;

const FRAME_HEARTBEAT: u64 = 0;
const FRAME_COMPOUND: u64 = 1;
const FRAME_COMPOUND_DIRECTED: u64 = 2;
const FRAME_DIRECTED: u64 = 3;

const CQS: [&str; 8] = [
    "CQ CQ CQ",
    "CQ DX",
    "CQ QRP",
    "CQ CONTEST",
    "CQ FIELD",
    "CQ FD",
    "CQ CQ",
    "CQ",
];

/// Directed commands: (text, code). Several texts share a code; the first is the one shown.
const COMMANDS: &[(&str, u8)] = &[
    (" SNR?", 0),
    ("?", 0),
    (" DIT DIT", 1),
    (" NACK", 2),
    (" HEARING?", 3),
    (" GRID?", 4),
    (">", 5),
    (" STATUS?", 6),
    (" STATUS", 7),
    (" HEARING", 8),
    (" MSG", 9),
    (" MSG TO:", 10),
    (" QUERY", 11),
    (" QUERY MSGS", 12),
    (" QUERY MSGS?", 12),
    (" QUERY CALL", 13),
    (" ACK", 14),
    (" GRID", 15),
    (" INFO?", 16),
    (" INFO", 17),
    (" FB", 18),
    (" HW CPY?", 19),
    (" SK", 20),
    (" RR", 21),
    (" QSL?", 22),
    (" QSL", 23),
    (" CMD", 24),
    (" SNR", 25),
    (" NO", 26),
    (" YES", 27),
    (" 73", 28),
    (" HEARTBEAT SNR", 29),
    (" AGN?", 30),
    (" ", 31),
];

fn command_text(code: u8) -> &'static str {
    // JS8Call shows the key that sorts first among those with the code (QMap::key)
    let mut keys: Vec<&str> = COMMANDS
        .iter()
        .filter(|c| c.1 == code)
        .map(|c| c.0)
        .collect();
    keys.sort();
    keys.first().copied().unwrap_or("")
}

fn command_code(text: &str) -> Option<u8> {
    COMMANDS.iter().find(|c| c.0 == text).map(|c| c.1)
}

fn is_snr_command(code: u8) -> bool {
    code == 25 || code == 29
}

fn format_snr(snr: i32) -> String {
    if !(-60..=60).contains(&snr) {
        return String::new();
    }
    if snr < 0 {
        format!("-{:02}", -snr)
    } else {
        format!("+{snr:02}")
    }
}

// ---------------------------------------------------------------- 72-bit frames

/// 12 frame characters -> 72 bits (one per byte).
pub fn frame_bits(frame: &str) -> Option<Vec<u8>> {
    let b = frame.as_bytes();
    if b.len() != 12 {
        return None;
    }
    let mut out = Vec::with_capacity(72);
    for &c in b {
        let v = ALPHABET.iter().position(|&a| a == c)? as u8;
        out.extend((0..6).rev().map(|k| (v >> k) & 1));
    }
    Some(out)
}

/// 72 bits -> 12 frame characters.
pub fn bits_frame(bits: &[u8]) -> String {
    bits.chunks(6)
        .map(|w| ALPHABET[w.iter().fold(0usize, |a, &b| a << 1 | b as usize)] as char)
        .collect()
}

fn int(bits: &[u8]) -> u64 {
    bits.iter().fold(0u64, |a, &b| a << 1 | b as u64)
}

fn put(bits: &mut Vec<u8>, v: u64, n: usize) {
    bits.extend((0..n).rev().map(|k| ((v >> k) & 1) as u8));
}

// ---------------------------------------------------------------- callsigns and grids

fn alnum(c: u8) -> Option<u32> {
    ALNUM.iter().position(|&a| a == c).map(|p| p as u32)
}

/// 28-bit callsign (portable flag separate).
fn pack_callsign(call: &str) -> Option<(u32, bool)> {
    let mut c = call.trim().to_ascii_uppercase();
    if let Some(&(_, off)) = BASECALLS.iter().find(|b| b.0 == c) {
        return Some((NBASECALL + off, false));
    }
    let mut portable = false;
    if let Some(s) = c.strip_suffix("/P") {
        c = s.to_string();
        portable = true;
    }
    if let Some(s) = c.strip_prefix("3DA0") {
        c = format!("3D0{s}");
    }
    if c.starts_with("3X")
        && c.as_bytes()
            .get(2)
            .map(|b| b.is_ascii_uppercase())
            .unwrap_or(false)
    {
        c = format!("Q{}", &c[2..]);
    }
    let n = c.len();
    if !(2..=6).contains(&n) {
        return None;
    }
    let mut perms = vec![c.clone()];
    match n {
        2 => perms.push(format!(" {c}   ")),
        3 => perms.extend([format!(" {c}  "), format!("{c}   ")]),
        4 => perms.extend([format!(" {c} "), format!("{c}  ")]),
        5 => perms.extend([format!(" {c}"), format!("{c} ")]),
        _ => {}
    }
    // pattern ([0-9A-Z ])([0-9A-Z])([0-9])([A-Z ])([A-Z ])([A-Z ]): the last permutation that fits
    let fits = |p: &[u8]| {
        p.len() == 6
            && (p[0].is_ascii_alphanumeric() && !p[0].is_ascii_lowercase() || p[0] == b' ')
            && (p[1].is_ascii_digit() || p[1].is_ascii_uppercase())
            && p[2].is_ascii_digit()
            && p[3..].iter().all(|&x| x.is_ascii_uppercase() || x == b' ')
    };
    let m = perms.iter().rev().find(|p| fits(p.as_bytes()))?;
    let b = m.as_bytes();
    let mut v = alnum(b[0])?;
    v = 36 * v + alnum(b[1])?;
    v = 10 * v + alnum(b[2])?;
    for &x in &b[3..6] {
        v = 27 * v + alnum(x)? - 10;
    }
    Some((v, portable))
}

fn unpack_callsign(mut v: u32, portable: bool) -> String {
    if let Some(&(name, _)) = BASECALLS.iter().find(|b| NBASECALL + b.1 == v) {
        return name.to_string();
    }
    let mut w = [b' '; 6];
    for i in (3..6).rev() {
        w[i] = ALNUM[(v % 27 + 10) as usize];
        v /= 27;
    }
    w[2] = ALNUM[(v % 10) as usize];
    v /= 10;
    w[1] = ALNUM[(v % 36) as usize];
    v /= 36;
    w[0] = ALNUM[(v as usize).min(38)];
    let mut c = String::from_utf8_lossy(&w).to_string();
    if let Some(s) = c.strip_prefix("3D0") {
        c = format!("3DA0{s}");
    }
    if c.starts_with('Q') && c.as_bytes()[1].is_ascii_uppercase() {
        c = format!("3X{}", &c[1..]);
    }
    if portable {
        c = format!("{}/P", c.trim());
    }
    c.trim().to_string()
}

/// 50-bit compound callsign (up to 11 characters, '/' allowed at positions 3 and 7).
fn pack_alnum50(s: &str) -> u64 {
    let mut w: Vec<u8> = s
        .bytes()
        .filter(|b| b.is_ascii_digit() || b.is_ascii_uppercase() || b" /@".contains(b))
        .collect();
    if w.len() > 3 && w[3] != b'/' {
        w.insert(3, b' ');
    }
    if w.len() > 7 && w[7] != b'/' {
        w.insert(7, b' ');
    }
    w.resize(11.max(w.len()), b' ');
    let a = |i: usize| alnum(w[i]).unwrap_or(36) as u64;
    let mut v = a(0);
    v = v * 38 + a(1);
    v = v * 38 + a(2);
    v = v * 2 + (w[3] == b'/') as u64;
    v = v * 38 + a(4);
    v = v * 38 + a(5);
    v = v * 38 + a(6);
    v = v * 2 + (w[7] == b'/') as u64;
    v = v * 38 + a(8);
    v = v * 38 + a(9);
    v * 38 + a(10)
}

fn unpack_alnum50(mut v: u64) -> String {
    let mut w = [b' '; 11];
    for i in [10, 9, 8] {
        w[i] = ALNUM[(v % 38) as usize];
        v /= 38;
    }
    w[7] = if v % 2 == 1 { b'/' } else { b' ' };
    v /= 2;
    for i in [6, 5, 4] {
        w[i] = ALNUM[(v % 38) as usize];
        v /= 38;
    }
    w[3] = if v % 2 == 1 { b'/' } else { b' ' };
    v /= 2;
    for i in [2, 1] {
        w[i] = ALNUM[(v % 38) as usize];
        v /= 38;
    }
    w[0] = ALNUM[((v % 39) as usize).min(38)];
    String::from_utf8_lossy(&w).replace(' ', "")
}

/// Maidenhead square -> (west-positive longitude, latitude) as JS8Call's grid2deg.
fn grid2deg(g: &str) -> Option<(f64, f64)> {
    let g = g.as_bytes();
    if g.len() < 4 {
        return None;
    }
    let up = |c: u8| c.to_ascii_uppercase();
    let nlong = 180 - 20 * (up(g[0]) as i32 - 'A' as i32);
    let n20d = 2 * (g[2] as i32 - '0' as i32);
    let dlong = nlong as f64 - n20d as f64 - (5.0 * 12.5) / 60.0; // "mm" sub-square
    let nlat = -90 + 10 * (up(g[1]) as i32 - 'A' as i32) + (g[3] as i32 - '0' as i32);
    let dlat = nlat as f64 + (2.5 * 12.5) / 60.0;
    Some((dlong, dlat))
}

fn deg2grid(mut dlong: f64, dlat: f64) -> String {
    if dlong < -180.0 {
        dlong += 360.0;
    }
    if dlong > 180.0 {
        dlong -= 360.0;
    }
    let nlong = (60.0 * (180.0 - dlong) / 5.0) as i32;
    let n1 = nlong / 240;
    let n2 = (nlong - 240 * n1) / 24;
    let nlat = (60.0 * (dlat + 90.0) / 2.5) as i32;
    let m1 = nlat / 240;
    let m2 = (nlat - 240 * m1) / 24;
    format!(
        "{}{}{}{}",
        (b'A' as i32 + n1) as u8 as char,
        (b'A' as i32 + m1) as u8 as char,
        (b'0' as i32 + n2) as u8 as char,
        (b'0' as i32 + m2) as u8 as char
    )
}

fn pack_grid(g: &str) -> u16 {
    match grid2deg(g.trim()) {
        // as JS8Call: int ilong = lon; int ilat = lat + 90 (both truncate toward zero)
        Some((lo, la)) => (((lo as i32 + 180) / 2) * 180 + (la + 90.0) as i32) as u16,
        None => NMAXGRID,
    }
}

fn unpack_grid(v: u16) -> String {
    if v > NBASEGRID {
        return String::new();
    }
    let dlat = (v % 180) as f64 - 90.0;
    let dlong = (v / 180) as f64 * 2.0 - 180.0 + 2.0;
    deg2grid(dlong, dlat)
}

fn is_grid4(g: &str) -> bool {
    let b = g.as_bytes();
    b.len() == 4
        && (b'A'..=b'R').contains(&b[0])
        && (b'A'..=b'R').contains(&b[1])
        && b[2].is_ascii_digit()
        && b[3].is_ascii_digit()
}

// ---------------------------------------------------------------- JSC dictionary coder

struct Dict {
    list: Vec<(u32, u32, Vec<u8>)>, // (index, size, word) in list order
    map: Vec<u32>,                  // index -> position in list
}

fn dict() -> &'static Dict {
    static D: OnceLock<Dict> = OnceLock::new();
    D.get_or_init(|| {
        let txt = include_str!("../../data/jsc_list.txt");
        let mut list = Vec::with_capacity(262_144);
        for l in txt.lines() {
            let mut it = l.splitn(3, '\t');
            let ix: u32 = it.next().unwrap().parse().unwrap();
            let size: u32 = it.next().unwrap().parse().unwrap();
            let w = it.next().unwrap().as_bytes();
            let mut word = Vec::with_capacity(w.len());
            let mut i = 0;
            while i < w.len() {
                if w[i] == b'\\' && i + 3 < w.len() + 1 && w.get(i + 1) == Some(&b'x') {
                    word.push(
                        u8::from_str_radix(std::str::from_utf8(&w[i + 2..i + 4]).unwrap(), 16)
                            .unwrap(),
                    );
                    i += 4;
                } else {
                    word.push(w[i]);
                    i += 1;
                }
            }
            list.push((ix, size, word));
        }
        let mut map = vec![0u32; list.len()];
        for (pos, e) in list.iter().enumerate() {
            map[e.0 as usize] = pos as u32;
        }
        Dict { list, map }
    })
}

const JSC_S: u32 = 7;
const JSC_C: u32 = 16 - JSC_S;

/// Index of the dictionary entry the encoder uses for the start of `w`.
fn jsc_lookup(w: &[u8]) -> Option<u32> {
    let d = dict();
    let first = *w.first()?;
    let &(_, count, start) = JSC_PREFIX.iter().find(|p| p.0 == first)?;
    if count == 1 {
        return Some(d.list[start as usize].0);
    }
    (start..start + count)
        .map(|i| &d.list[i as usize])
        .find(|e| w.len() >= e.1 as usize && w[..e.1 as usize] == e.2[..e.1 as usize])
        .map(|e| e.0)
}

fn jsc_codeword(index: u32, separate: bool) -> Vec<u8> {
    let mut parts: Vec<Vec<u8>> = Vec::new();
    let mut first = Vec::new();
    put(
        &mut first,
        (((index % JSC_S) << 1) + separate as u32) as u64,
        5,
    );
    parts.push(first);
    let mut x = index / JSC_S;
    while x > 0 {
        x -= 1;
        let mut p = Vec::new();
        put(&mut p, ((x % JSC_C) + JSC_S) as u64, 4);
        parts.insert(0, p);
        x /= JSC_C;
    }
    parts.concat()
}

/// Text -> (codeword bits, characters covered) per dictionary token, as JSC::compress.
fn jsc_compress(text: &str) -> Vec<(Vec<u8>, usize)> {
    let d = dict();
    let mut out = Vec::new();
    let words: Vec<&str> = text.split(' ').collect();
    let n = words.len();
    for (i, w0) in words.iter().enumerate() {
        let last_word = i == n - 1;
        let (mut w, is_space) = if w0.is_empty() && !last_word {
            (b" ".to_vec(), true)
        } else {
            (w0.as_bytes().to_vec(), false)
        };
        while !w.is_empty() {
            let Some(ix) = jsc_lookup(&w) else { break };
            let size = d.list[d.map[ix as usize] as usize].1 as usize;
            w = w[size.min(w.len())..].to_vec();
            let sep = w.is_empty() && !is_space && !last_word;
            out.push((jsc_codeword(ix, sep), size + sep as usize));
        }
    }
    out
}

/// Bits -> text, as JSC::decompress.
fn jsc_decompress(bits: &[u8]) -> String {
    let d = dict();
    let (s, c) = (JSC_S, JSC_C);
    let mut base = [0u32; 8];
    for k in 1..8 {
        base[k] = base[k - 1] + s * c.pow(k as u32 - 1);
    }
    let mut bytes = Vec::new();
    let mut seps = std::collections::VecDeque::new();
    let mut i = 0;
    while i + 4 <= bits.len() {
        let b = int(&bits[i..i + 4]) as u32;
        bytes.push(b);
        i += 4;
        if b < s {
            if i < bits.len() && bits[i] == 1 {
                seps.push_back(bytes.len() - 1);
            }
            i += 1;
        }
    }
    let mut out = Vec::new();
    let mut start = 0;
    while start < bytes.len() {
        let (mut k, mut j) = (0usize, 0u32);
        while start + k < bytes.len() && bytes[start + k] >= s {
            j = j * c + (bytes[start + k] - s);
            k += 1;
        }
        if j as usize >= d.map.len() || start + k >= bytes.len() {
            break;
        }
        j = j * s + bytes[start + k] + base[k.min(7)];
        if j as usize >= d.map.len() {
            break;
        }
        out.extend_from_slice(&d.list[d.map[j as usize] as usize].2);
        if seps.front() == Some(&(start + k)) {
            out.push(b' ');
            seps.pop_front();
        }
        start += k + 1;
    }
    out.iter().map(|&b| b as char).collect() // Latin-1
}

fn huff_decode(bits: &[u8]) -> String {
    let mut keys: Vec<(&str, &str)> = HUFF.to_vec();
    keys.sort_by(|a, b| a.0.cmp(b.0)); // QMap order
    let mut s: String = bits
        .iter()
        .map(|&b| if b == 1 { '1' } else { '0' })
        .collect();
    let mut text = String::new();
    loop {
        let mut found = false;
        for (k, code) in &keys {
            if s.starts_with(code) {
                if *k == "\x04" {
                    text.push(' ');
                    return text;
                }
                text.push_str(k);
                s = s[code.len()..].to_string();
                found = true;
            }
        }
        if !found || s.is_empty() {
            return text;
        }
    }
}

/// Pad a bit vector to 72 bits: a 0, then 1s.
fn pad72(mut bits: Vec<u8>) -> Vec<u8> {
    let pad = 72 - bits.len();
    for i in 0..pad {
        bits.push((i != 0) as u8);
    }
    bits
}

/// Strip the padding: everything from the last 0.
fn unpad(bits: &[u8]) -> &[u8] {
    match bits.iter().rposition(|&b| b == 0) {
        Some(n) => &bits[..n],
        None => bits,
    }
}

// ---------------------------------------------------------------- frames

/// A decoded frame, as JS8Call displays it.
pub fn unpack(frame: &str, itype: u8) -> Option<String> {
    let bits = frame_bits(frame)?;
    if itype & TYPE_DATA != 0 {
        let t = jsc_decompress(unpad(&bits));
        return (!t.is_empty()).then_some(t);
    }
    let flag = int(&bits[0..3]);
    let rem8 = int(&bits[64..72]) as u8;
    match flag {
        FRAME_HEARTBEAT | FRAME_COMPOUND | FRAME_COMPOUND_DIRECTED => {
            let call = unpack_alnum50(int(&bits[3..53]));
            let num = ((int(&bits[53..64]) as u16) << 5) | (rem8 >> 3) as u16;
            let bits3 = rem8 & 7;
            if flag == FRAME_HEARTBEAT {
                let grid = unpack_grid(num & 0x7fff);
                let what = if num & 0x8000 != 0 {
                    format!("@ALLCALL {}", CQS[bits3 as usize])
                } else {
                    "@HB HEARTBEAT".to_string()
                };
                Some(format!("{call}: {what} {grid}").trim_end().to_string())
            } else if num <= NBASEGRID {
                Some(
                    format!("{call}: {}", unpack_grid(num))
                        .trim_end()
                        .to_string(),
                )
            } else if (NUSERGRID..NMAXGRID).contains(&num) {
                let v = (num - NUSERGRID) as u8;
                let (code, n) = if v & 0x80 != 0 {
                    (if v & 0x40 != 0 { 29 } else { 25 }, (v & 0x3f) as i32)
                } else {
                    (v & 0x7f, 0)
                };
                let mut s = format!("{call}{}", command_text(code));
                if is_snr_command(code) {
                    s.push(' ');
                    s.push_str(&format_snr(n - 31));
                }
                Some(s)
            } else {
                Some(format!("{call}:"))
            }
        }
        FRAME_DIRECTED => {
            let from = unpack_callsign(int(&bits[3..31]) as u32, rem8 >> 7 & 1 == 1);
            let to = unpack_callsign(int(&bits[31..59]) as u32, rem8 >> 6 & 1 == 1);
            let code = int(&bits[59..64]) as u8;
            let extra = (rem8 % 64) as i32;
            let cmd = command_text(code);
            let mut s = format!("{from}: {to}{cmd}");
            if extra != 0 {
                s.push(' ');
                s.push_str(&if is_snr_command(code) {
                    format_snr(extra - 31)
                } else {
                    (extra - 31).to_string()
                });
            }
            Some(s)
        }
        _ => {
            // legacy data frame: 1, compressed flag, payload, padding
            let b = unpad(&bits[1..]);
            if b.is_empty() {
                return None;
            }
            Some(if b[0] == 1 {
                jsc_decompress(&b[1..])
            } else {
                huff_decode(&b[1..])
            })
        }
    }
}

fn frame_of(bits: Vec<u8>) -> String {
    bits_frame(&bits)
}

/// Heartbeat (`cq` = None) or CQ frame for `call` with an optional 4-character grid.
pub fn heartbeat(call: &str, grid: &str, cq: Option<&str>) -> Result<String, String> {
    let mut num = if is_grid4(grid) {
        pack_grid(grid)
    } else {
        NMAXGRID
    };
    let mut bits3 = 0u8;
    if let Some(c) = cq {
        num |= 0x8000;
        bits3 = CQS
            .iter()
            .position(|&x| x == c)
            .ok_or(format!("unknown CQ form '{c}'"))? as u8;
    }
    compound_frame(call, FRAME_HEARTBEAT, num, bits3)
}

fn compound_frame(call: &str, flag: u64, num: u16, bits3: u8) -> Result<String, String> {
    let p = pack_alnum50(&call.to_ascii_uppercase());
    if p == 0 {
        return Err(format!("cannot pack callsign '{call}'"));
    }
    let mut b = Vec::with_capacity(72);
    put(&mut b, flag, 3);
    put(&mut b, p, 50);
    put(&mut b, ((num >> 5) & 0x7ff) as u64, 11);
    put(&mut b, (((num & 0x1f) as u64) << 3) | bits3 as u64, 8);
    Ok(frame_of(b))
}

/// Directed frame "FROM: TO CMD [num]".
pub fn directed(from: &str, to: &str, cmd: &str, num: Option<i32>) -> Result<String, String> {
    let code = command_code(cmd).ok_or(format!("unknown command '{cmd}'"))?;
    let (pf, portf) = pack_callsign(from).ok_or(format!("cannot pack callsign '{from}'"))?;
    let (pt, portt) = pack_callsign(to).ok_or(format!("cannot pack callsign '{to}'"))?;
    let inum = num.map(|n| (n.clamp(-30, 31) + 31) as u64).unwrap_or(0);
    let mut b = Vec::with_capacity(72);
    put(&mut b, FRAME_DIRECTED, 3);
    put(&mut b, pf as u64, 28);
    put(&mut b, pt as u64, 28);
    put(&mut b, (code % 32) as u64, 5);
    put(
        &mut b,
        ((portf as u64) << 7) | ((portt as u64) << 6) | inum,
        8,
    );
    Ok(frame_of(b))
}

/// Something a message can be addressed to: a callsign, a compound callsign (with '/') or a
/// group ("@NAME").
pub fn is_target(w: &str) -> bool {
    if pack_callsign(w).is_some() {
        return true;
    }
    let ok_chars = w
        .bytes()
        .all(|b| b.is_ascii_digit() || b.is_ascii_uppercase() || b == b'/' || b == b'@');
    let n = w.len();
    ok_chars
        && (2..=11).contains(&n)
        && ((w.starts_with('@') && !w[1..].contains('@'))
            || (w.contains('/') && w.bytes().any(|b| b.is_ascii_digit()) && !w.contains('@')))
}

/// The directed command at the start of `rest` (the text after the addressee), its number
/// (SNR reports) and the text after it: "SNR?" -> (" SNR?", None, ""), "SNR -07" -> (" SNR",
/// Some(-7), ""), "MSG HELLO" -> (" MSG", None, "HELLO"), "HELLO" -> (" ", None, "HELLO").
pub fn parse_command(rest: &str) -> (&'static str, Option<i32>, &str) {
    let rest = rest.trim();
    if rest.is_empty() {
        return (" ", None, "");
    }
    for (prefix, cmd) in [("HEARTBEAT SNR ", " HEARTBEAT SNR"), ("SNR ", " SNR")] {
        if let Some(n) = rest
            .strip_prefix(prefix)
            .and_then(|v| v.trim().parse::<i32>().ok())
        {
            return (cmd, Some(n.clamp(-30, 31)), "");
        }
    }
    // the longest command that the text starts with, as a whole word
    let padded = format!(" {rest}");
    let best = COMMANDS
        .iter()
        .filter(|c| c.0.starts_with(' ') && c.0.len() > 1 && c.1 != 25 && c.1 != 29)
        .filter(|c| {
            padded == c.0
                || padded.starts_with(&format!("{} ", c.0))
                // "MSG TO:W1AW ..." runs the addressee straight on
                || (c.0.ends_with(':') && padded.starts_with(c.0))
        })
        .max_by_key(|c| c.0.len());
    match best {
        Some(&(cmd, _)) => (cmd, None, rest[cmd.len() - 1..].trim()),
        None => (" ", None, rest),
    }
}

/// Commands whose text JS8Call collects over several frames before acting on it (varicode.cpp
/// buffered_cmds): relay, MSG, MSG TO:, QUERY, QUERY MSGS, QUERY CALL, GRID, CMD.
const BUFFERED: [u8; 8] = [5, 9, 10, 11, 12, 13, 15, 24];

/// Checksum length in bits for a buffered command's text (varicode.cpp checksum_cmds).
fn checksum_bits(code: u8) -> u32 {
    match code {
        5 | 9 | 10 | 11 | 12 | 13 | 24 => 16,
        _ => 0,
    }
}

/// JS8Call's 16-bit checksum of a buffered command's text: CRC-16/KERMIT, written as three
/// characters of its 41-character alphabet.
pub fn checksum16(text: &str) -> String {
    const A: &[u8; 41] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ+-./?";
    let mut crc: u16 = 0;
    for &b in text.as_bytes() {
        crc ^= b as u16;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0x8408
            } else {
                crc >> 1
            };
        }
    }
    let v = crc as usize;
    let a = v / (41 * 41);
    let b = (v - a * 41 * 41) / 41;
    let c = v % 41;
    [A[a], A[b], A[c]].iter().map(|&x| x as char).collect()
}

/// The text of a received buffered command, checked as JS8Call does: `cmd` as `parse_command`
/// returns it, `data` everything after it. Returns the text without its checksum, or None if the
/// checksum is wrong (JS8Call drops such messages). Commands that are not buffered pass as they
/// are.
pub fn check_buffered(cmd: &str, data: &str) -> Option<String> {
    let code = command_code(cmd)?;
    let d = data.trim();
    if !BUFFERED.contains(&code) || checksum_bits(code) == 0 {
        return Some(d.to_string());
    }
    if d.len() < 4 || !d.is_char_boundary(d.len() - 3) {
        return None;
    }
    let (body, cs) = (d[..d.len() - 4].to_string(), &d[d.len() - 3..]);
    (checksum16(&body) == cs).then_some(body)
}

/// Is this a command whose text JS8Call buffers (and checksums)?
pub fn is_buffered(cmd: &str) -> bool {
    command_code(cmd).is_some_and(|c| BUFFERED.contains(&c))
}

/// Compound directed frame: an addressee that only packs as a compound callsign (a group such as
/// "@NORFOLK", or "VE3/W1AW") with a command, as JS8Call's packCompoundFrame.
fn compound_directed(to: &str, cmd: &str, num: Option<i32>) -> Result<String, String> {
    let code = command_code(cmd).ok_or(format!("unknown command '{cmd}'"))?;
    let v: u16 = if is_snr_command(code) {
        let n = (num.unwrap_or(0).clamp(-30, 31) + 31) as u16;
        0x80 | if code == 29 { 0x40 } else { 0 } | (n & 0x3f)
    } else {
        (code & 0x7f) as u16
    };
    compound_frame(to, FRAME_COMPOUND_DIRECTED, NUSERGRID + v, 0)
}

/// Directed commands as an operator types them after the addressee (for a menu).
pub fn command_menu() -> Vec<&'static str> {
    let mut v: Vec<&str> = Vec::new();
    for &(c, code) in COMMANDS {
        let t = c.trim();
        if c.starts_with(' ') && !t.is_empty() && code != 29 && !v.contains(&t) {
            v.push(t);
        }
    }
    v
}

/// "Fast data" frames (type bit 4): text JSC-compressed into as many frames as needed.
pub fn data_frames(text: &str) -> Vec<String> {
    let toks = jsc_compress(text);
    let mut frames = Vec::new();
    let mut cur: Vec<u8> = Vec::new();
    for (bits, _) in toks {
        if cur.len() + bits.len() >= 72 {
            frames.push(frame_of(pad72(std::mem::take(&mut cur))));
        }
        cur.extend(bits);
    }
    if !cur.is_empty() || frames.is_empty() {
        frames.push(frame_of(pad72(cur)));
    }
    frames
}

/// Frames for a message from `mycall`, with their transmission types, in the usual JS8Call
/// shapes: "CQ" / "HB" alone; "CALL CMD" (a directed command); "CALL text..." (directed free
/// text: a directed frame then data); anything else (identified free text: a compound frame then
/// data).
pub fn build(mycall: &str, grid: &str, text: &str) -> Result<Vec<(String, u8)>, String> {
    let text = text.trim().to_ascii_uppercase();
    let mycall = mycall.to_ascii_uppercase();
    let mut frames: Vec<String>;
    let mut ndata = 0;
    if let Some(cq) = CQS.iter().find(|&&c| text == c) {
        frames = vec![heartbeat(&mycall, grid, Some(cq))?];
    } else if text == "HB" || text == "HEARTBEAT" {
        frames = vec![heartbeat(&mycall, grid, None)?];
    } else {
        let (to, rest) = text.split_once(' ').unwrap_or((&text, ""));
        if is_target(to) && to != mycall {
            let (cmd, num, tail) = parse_command(rest);
            frames = if pack_callsign(to).is_some() && pack_callsign(&mycall).is_some() {
                vec![directed(&mycall, to, cmd, num)?]
            } else {
                // a group or compound callsign that has no 28-bit code: JS8Call's compound
                // frame (from) then compound directed frame (to, command)
                vec![
                    compound_frame(&mycall, FRAME_COMPOUND, NMAXGRID, 0)?,
                    compound_directed(to, cmd, num)?,
                ]
            };
            if !tail.is_empty() {
                let code = command_code(cmd).unwrap_or(31);
                let data = if BUFFERED.contains(&code) {
                    // JS8Call strips the space after a buffered command and appends a checksum,
                    // without which it discards the message
                    match checksum_bits(code) {
                        16 => format!("{tail} {}", checksum16(tail)),
                        _ => tail.to_string(),
                    }
                } else if cmd == " " {
                    tail.to_string()
                } else {
                    // after another command word the text keeps its own leading space
                    format!(" {tail}")
                };
                let d = data_frames(&format!("{data} "));
                ndata = d.len();
                frames.extend(d);
            }
        } else {
            let d = data_frames(&format!("{text} "));
            ndata = d.len();
            frames = vec![compound_frame(&mycall, FRAME_COMPOUND, NMAXGRID, 0)?];
            frames.extend(d);
        }
    }
    let n = frames.len();
    Ok(frames
        .into_iter()
        .enumerate()
        .map(|(i, f)| {
            let mut t = 0;
            if i == 0 {
                t |= TYPE_FIRST;
            }
            if i == n - 1 {
                t |= TYPE_LAST;
            }
            if i >= n - ndata {
                t |= TYPE_DATA;
            }
            (f, t)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callsigns_and_grids() {
        for c in [
            "KQ4TGD", "W1AW", "K1ABC/P", "3DA0XYZ", "@ALLCALL", "G4ABC", "VK2XY",
        ] {
            let (v, p) = pack_callsign(c).unwrap();
            assert_eq!(unpack_callsign(v, p), c, "{c}");
        }
        for g in ["FM16", "EM73", "JO22", "AA00", "RR99"] {
            assert_eq!(unpack_grid(pack_grid(g)), g, "{g}");
        }
        for c in ["KQ4TGD", "VE3/W1AW", "W1AW/MM"] {
            assert_eq!(unpack_alnum50(pack_alnum50(c)), c, "{c}");
        }
    }

    fn joined(fr: &[(String, u8)]) -> String {
        fr.iter()
            .map(|(f, t)| unpack(f, *t).unwrap())
            .collect::<Vec<_>>()
            .join("")
    }

    #[test]
    fn checksum_matches_crc16_kermit() {
        // CRC-16/KERMIT("123456789") = 0x2189 = 8585 = 5*1681 + 4*41 + 16 -> "54G"
        assert_eq!(checksum16("123456789"), "54G");
    }

    #[test]
    fn commands_snr_and_groups() {
        // compact SNR report: one directed frame
        let fr = build("KQ4TGD", "FM16", "W1AW SNR -07").unwrap();
        assert_eq!(fr.len(), 1);
        assert_eq!(joined(&fr), "KQ4TGD: W1AW SNR -07");
        let fr = build("KQ4TGD", "FM16", "W1AW SNR +5").unwrap();
        assert_eq!(joined(&fr), "KQ4TGD: W1AW SNR +05");
        assert_eq!(
            joined(&build("KQ4TGD", "FM16", "W1AW SNR?").unwrap()),
            "KQ4TGD: W1AW SNR?"
        );
        assert_eq!(
            joined(&build("KQ4TGD", "FM16", "W1AW HEARING?").unwrap()),
            "KQ4TGD: W1AW HEARING?"
        );
        // a command with text after it
        // a buffered command: text without its leading space, plus JS8Call's checksum
        let fr = build("KQ4TGD", "FM16", "W1AW MSG SEE YOU AT THE NET").unwrap();
        assert!(fr.len() >= 2);
        let cs = checksum16("SEE YOU AT THE NET");
        assert_eq!(
            joined(&fr),
            format!("KQ4TGD: W1AW MSGSEE YOU AT THE NET {cs} ")
        );
        assert_eq!(
            check_buffered(" MSG", &format!("SEE YOU AT THE NET {cs} ")).as_deref(),
            Some("SEE YOU AT THE NET")
        );
        assert_eq!(check_buffered(" MSG", "SEE YOU AT THE NET XXX"), None);
        let fr = build("KQ4TGD", "FM16", "W1AW MSG TO:K1ABC HELLO").unwrap();
        let cs = checksum16("K1ABC HELLO");
        assert_eq!(
            joined(&fr),
            format!("KQ4TGD: W1AW MSG TO:K1ABC HELLO {cs} ")
        );
        let fr = build("KQ4TGD", "FM16", "W1AW QUERY MSG 12").unwrap();
        assert_eq!(
            joined(&fr),
            format!("KQ4TGD: W1AW QUERYMSG 12 {} ", checksum16("MSG 12"))
        );
        assert_eq!(
            joined(&build("KQ4TGD", "FM16", "W1AW QUERY MSGS").unwrap()),
            "KQ4TGD: W1AW QUERY MSGS"
        );
        // non-buffered command with text keeps the space
        let fr = build("KQ4TGD", "FM16", "W1AW ACK THANKS").unwrap();
        assert_eq!(joined(&fr), "KQ4TGD: W1AW ACK THANKS ");
        // standard groups have their own codes: one directed frame
        let fr = build("KQ4TGD", "FM16", "@AMRRON SNR?").unwrap();
        assert_eq!(fr.len(), 1);
        assert_eq!(joined(&fr), "KQ4TGD: @AMRRON SNR?");
        let fr = build("KQ4TGD", "FM16", "@ALLCALL HELLO ALL").unwrap();
        assert_eq!(joined(&fr), "KQ4TGD: @ALLCALL HELLO ALL ");
        // a custom group: compound frame + compound directed frame (+ data)
        let fr = build("KQ4TGD", "FM16", "@NORFOLK NET TONIGHT AT 8").unwrap();
        assert_eq!(joined(&fr), "KQ4TGD:@NORFOLK NET TONIGHT AT 8 ");
        let fr = build("KQ4TGD", "FM16", "@NORFOLK SNR?").unwrap();
        assert_eq!(fr.len(), 2);
        assert_eq!(joined(&fr), "KQ4TGD:@NORFOLK SNR?");
        let fr = build("KQ4TGD", "FM16", "@NORFOLK SNR -12").unwrap();
        assert_eq!(joined(&fr), "KQ4TGD:@NORFOLK SNR -12");
        // a compound callsign
        let fr = build("KQ4TGD", "FM16", "VE3/W1AW GRID?").unwrap();
        assert_eq!(joined(&fr), "KQ4TGD:VE3/W1AW GRID?");
        // plain text is still free text
        assert_eq!(
            joined(&build("KQ4TGD", "FM16", "HELLO WORLD").unwrap()),
            "KQ4TGD:HELLO WORLD "
        );
        assert!(command_menu().contains(&"SNR?") && command_menu().contains(&"QUERY MSGS"));
        assert!(
            is_target("@NORFOLK") && is_target("W1AW") && !is_target("HELLO") && !is_target("@")
        );
    }

    #[test]
    fn dictionary_round_trip() {
        let t = "HELLO FROM NORFOLK, ALL WELL HERE. 73 ";
        let bits: Vec<u8> = jsc_compress(t).into_iter().flat_map(|x| x.0).collect();
        assert_eq!(jsc_decompress(&bits), t);
    }

    #[test]
    fn frames_round_trip() {
        let f = heartbeat("KQ4TGD", "FM16", Some("CQ CQ CQ")).unwrap();
        assert_eq!(unpack(&f, 0).unwrap(), "KQ4TGD: @ALLCALL CQ CQ CQ FM16");
        let f = heartbeat("KQ4TGD", "FM16", None).unwrap();
        assert_eq!(unpack(&f, 0).unwrap(), "KQ4TGD: @HB HEARTBEAT FM16");
        let f = directed("KQ4TGD", "W1AW", " SNR?", None).unwrap();
        assert_eq!(unpack(&f, 0).unwrap(), "KQ4TGD: W1AW SNR?");
        let f = directed("W1AW", "KQ4TGD", " SNR", Some(-7)).unwrap();
        assert_eq!(unpack(&f, 0).unwrap(), "W1AW: KQ4TGD SNR -07");
        let fr = build("KQ4TGD", "FM16", "W1AW GOOD MORNING, SIGNAL IS STRONG HERE").unwrap();
        assert!(fr.len() >= 3);
        assert_eq!(fr[0].1 & (TYPE_FIRST | TYPE_DATA), TYPE_FIRST);
        assert_eq!(fr.last().unwrap().1 & TYPE_LAST, TYPE_LAST);
        let text: String = fr
            .iter()
            .map(|(f, t)| unpack(f, *t).unwrap())
            .collect::<Vec<_>>()
            .join("");
        assert_eq!(text, "KQ4TGD: W1AW GOOD MORNING, SIGNAL IS STRONG HERE ");
    }
}
