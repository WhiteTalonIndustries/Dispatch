// SPDX-License-Identifier: GPL-3.0-or-later
//! FT8 against real on-air recordings and WSJT-X's decodes of them: ft8_lib's test/wav set
//! (27 slots, 12 kHz). Point DISPATCH_FT8_WAVS at that folder; skipped when it is not set.
//!     DISPATCH_FT8_WAVS=~/Desktop/mfsk64/ref/ft8_lib-master/test/wav \
//!       cargo test --release -p dispatch-modes --test ft8_recordings -- --nocapture

use dispatch_modes::ft8::{decode, CallHash};

fn read_wav(path: &std::path::Path) -> Vec<f64> {
    let b = std::fs::read(path).unwrap();
    let mut i = 12;
    while &b[i..i + 4] != b"data" {
        i += 8 + u32::from_le_bytes(b[i + 4..i + 8].try_into().unwrap()) as usize;
    }
    let n = u32::from_le_bytes(b[i + 4..i + 8].try_into().unwrap()) as usize;
    b[i + 8..(i + 8 + n).min(b.len())]
        .chunks(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]) as f64 / 32768.0)
        .collect()
}

/// Messages in a WSJT-X decode listing: the text after "~  ", without the country note.
fn expected(path: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter_map(|l| l.split_once("~  ").map(|(_, m)| m))
        .map(|m| m.split("  ").next().unwrap().trim().to_string())
        .collect()
}

#[test]
fn wsjtx_recordings() {
    let Ok(dir) = std::env::var("DISPATCH_FT8_WAVS") else {
        eprintln!("DISPATCH_FT8_WAVS not set; skipped");
        return;
    };
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().map(|e| e == "wav").unwrap_or(false))
        .filter(|p| p.with_extension("txt").exists())
        .collect();
    files.sort();
    let (mut want, mut got, mut extra) = (0, 0, 0);
    for f in &files {
        let exp = expected(&f.with_extension("txt"));
        let mut h = CallHash::new();
        let d = decode(&read_wav(f), &mut h);
        let hit = exp
            .iter()
            .filter(|m| d.iter().any(|x| &x.text == *m))
            .count();
        let unexp: Vec<&String> = d
            .iter()
            .map(|x| &x.text)
            .filter(|t| !exp.contains(t))
            .collect();
        eprintln!(
            "{:<22} WSJT-X {:3}  found {:3}  not in WSJT-X list {:?}",
            f.file_name().unwrap().to_string_lossy(),
            exp.len(),
            hit,
            unexp
        );
        want += exp.len();
        got += hit;
        extra += unexp.len();
    }
    eprintln!(
        "total: {got} of {want} WSJT-X decodes ({:.0}%), {extra} others",
        100.0 * got as f64 / want as f64
    );
    assert!(got * 2 >= want, "fewer than half of WSJT-X's decodes");
}
