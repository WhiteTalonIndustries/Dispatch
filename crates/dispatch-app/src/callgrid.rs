// SPDX-License-Identifier: GPL-3.0-or-later
//! Approximate 4-character grids of US amateur callsigns, from the ZIP codes in the FCC licence
//! file. A licence address is often not where the station is, so these are only shown on
//! Dispatch's own map, marked approximate: never transmitted and never sent to TAK.
//!
//! `data/callgrid.bin` and its format come from JS8-Tactical (S2 Underground, GPL-3.0), built
//! from FCC ULS and US Census data, both public domain. Big-endian: "JS8G", version 1, 3 reserved
//! bytes, u32 count, u32 date (yyyymmdd), then {u32 call, u16 grid} sorted by call.

static DATA: &[u8] = include_bytes!("../data/callgrid.bin");
const HEADER: usize = 16;
const RECORD: usize = 6;

/// Base-37 value of a callsign. None for anything that can't be in the table; a "/" means the
/// station is away from its licence address.
fn encode(call: &str) -> Option<u32> {
    let c = call.trim().as_bytes();
    if !(3..=6).contains(&c.len()) {
        return None;
    }
    let mut v = 0u32;
    for i in 0..6 {
        let d = match c.get(i).map(u8::to_ascii_uppercase) {
            None => 0,
            Some(b @ b'0'..=b'9') => b - b'0' + 1,
            Some(b @ b'A'..=b'Z') => b - b'A' + 11,
            Some(_) => return None,
        };
        v = v.checked_mul(37)?.checked_add(d as u32)?;
    }
    Some(v)
}

fn grid_text(i: u16) -> Option<String> {
    if i >= 32_400 {
        return None;
    }
    let f = i / 100;
    let c = |base: u8, v: u16| (base + v as u8) as char;
    Some(
        [
            c(b'A', f / 18),
            c(b'A', f % 18),
            c(b'0', i / 10 % 10),
            c(b'0', i % 10),
        ]
        .iter()
        .collect(),
    )
}

/// The grid of a call's licence address, if it is a US call in the table.
pub fn lookup(call: &str) -> Option<String> {
    let want = encode(call)?;
    let (recs, _) = DATA.get(HEADER..)?.as_chunks::<RECORD>();
    let key = |r: &[u8; RECORD]| u32::from_be_bytes([r[0], r[1], r[2], r[3]]);
    let i = recs.binary_search_by_key(&want, key).ok()?;
    grid_text(u16::from_be_bytes([recs[i][4], recs[i][5]]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_is_whole_and_sorted() {
        assert_eq!(&DATA[..5], b"JS8G\x01");
        let n = u32::from_be_bytes(DATA[8..12].try_into().unwrap()) as usize;
        assert_eq!(DATA.len(), HEADER + n * RECORD);
        let keys: Vec<&[u8]> = DATA[HEADER..].chunks(RECORD).map(|r| &r[..4]).collect();
        assert!(keys.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn lookups() {
        // the ARRL's station, Newington, Connecticut
        assert_eq!(lookup("w1aw").as_deref(), Some("FN31"));
        for c in ["W1AW/P", "AB", "VE3ABCD", "K1-AB", "ZZZZZZ", ""] {
            assert_eq!(lookup(c), None, "{c}");
        }
        assert_eq!(grid_text(8_465).as_deref(), Some("EM65"));
        assert_eq!(grid_text(32_399).as_deref(), Some("RR99"));
        assert_eq!(grid_text(32_400), None);
    }
}
