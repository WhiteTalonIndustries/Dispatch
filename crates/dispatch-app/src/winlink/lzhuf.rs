// SPDX-License-Identifier: GPL-3.0-or-later AND MIT
//! LZHUF, the compression Winlink's B2F messages use: LZSS with an adaptive Huffman code.
//!
//! Follows wl2k-go's port (Copyright (c) 2016 Martin Hebnes Pedersen LA5NTA, MIT; see
//! LICENSE-winlink) of lzhuf.c by Haruhiko Okumura, Haruyasu Yoshizaki and Kenji Rikitake. The B2
//! form is a CRC-16 of what follows (2 bytes), the plain length (4 bytes, both little-endian) and
//! the compressed bits.

const N: usize = 2048;
const F: usize = 60;
const NIL: usize = N;
const THRESHOLD: usize = 2;
const CHARS: usize = 256 - THRESHOLD + F;
const T: usize = CHARS * 2 - 1;
const ROOT: usize = T - 1;
const MAX_FREQ: u32 = 0x8000;

// The upper 6 bits of a position: its code (left-aligned) and length, and the way back.
#[rustfmt::skip]
const P_CODE: [u8; 64] = [
    0, 32, 48, 64, 80, 88, 96, 104, 112, 120, 128, 136, 144, 148, 152, 156,
    160, 164, 168, 172, 176, 180, 184, 188, 192, 194, 196, 198, 200, 202, 204, 206,
    208, 210, 212, 214, 216, 218, 220, 222, 224, 226, 228, 230, 232, 234, 236, 238,
    240, 241, 242, 243, 244, 245, 246, 247, 248, 249, 250, 251, 252, 253, 254, 255,
];
#[rustfmt::skip]
const P_LEN: [u8; 64] = [
    3, 4, 4, 4, 5, 5, 5, 5, 5, 5, 5, 5, 6, 6, 6, 6,
    6, 6, 6, 6, 6, 6, 6, 6, 7, 7, 7, 7, 7, 7, 7, 7,
    7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7,
    8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8,
];
#[rustfmt::skip]
const D_CODE: [u8; 256] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2,
    3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3,
    4, 4, 4, 4, 4, 4, 4, 4, 5, 5, 5, 5, 5, 5, 5, 5,
    6, 6, 6, 6, 6, 6, 6, 6, 7, 7, 7, 7, 7, 7, 7, 7,
    8, 8, 8, 8, 8, 8, 8, 8, 9, 9, 9, 9, 9, 9, 9, 9,
    10, 10, 10, 10, 10, 10, 10, 10, 11, 11, 11, 11, 11, 11, 11, 11,
    12, 12, 12, 12, 13, 13, 13, 13, 14, 14, 14, 14, 15, 15, 15, 15,
    16, 16, 16, 16, 17, 17, 17, 17, 18, 18, 18, 18, 19, 19, 19, 19,
    20, 20, 20, 20, 21, 21, 21, 21, 22, 22, 22, 22, 23, 23, 23, 23,
    24, 24, 25, 25, 26, 26, 27, 27, 28, 28, 29, 29, 30, 30, 31, 31,
    32, 32, 33, 33, 34, 34, 35, 35, 36, 36, 37, 37, 38, 38, 39, 39,
    40, 40, 41, 41, 42, 42, 43, 43, 44, 44, 45, 45, 46, 46, 47, 47,
    48, 49, 50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63,
];
#[rustfmt::skip]
const D_LEN: [u8; 256] = [
    3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3,
    3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3,
    4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4,
    4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4,
    4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4,
    5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5,
    5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5,
    5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5,
    5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5,
    6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6,
    6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6,
    6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6,
    7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7,
    7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7,
    7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7,
    8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8,
];

/// CRC-16 (XMODEM: polynomial 0x1021, starting at 0).
fn crc16(parts: &[&[u8]]) -> u16 {
    let mut crc = 0u16;
    for &b in parts.iter().copied().flatten() {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 { (crc << 1) ^ 0x1021 } else { crc << 1 };
        }
    }
    crc
}

/// The adaptive Huffman tree.
struct Tree {
    freq: [u32; T + 1],
    parent: [usize; T + CHARS],
    son: [usize; T],
}

impl Tree {
    fn new() -> Tree {
        let mut t = Tree {
            freq: [0; T + 1],
            parent: [0; T + CHARS],
            son: [0; T],
        };
        for i in 0..CHARS {
            t.freq[i] = 1;
            t.son[i] = i + T;
            t.parent[i + T] = i;
        }
        let mut i = 0;
        for j in CHARS..=ROOT {
            t.freq[j] = t.freq[i] + t.freq[i + 1];
            t.son[j] = i;
            t.parent[i] = j;
            t.parent[i + 1] = j;
            i += 2;
        }
        t.freq[T] = 0xffff;
        t.parent[ROOT] = 0;
        t
    }

    /// Halve the counts and build the tree again.
    fn rebuild(&mut self) {
        let mut j = 0;
        for i in 0..T {
            if self.son[i] >= T {
                self.freq[j] = self.freq[i].div_ceil(2);
                self.son[j] = self.son[i];
                j += 1;
            }
        }
        let mut i = 0;
        for j in CHARS..T {
            let f = self.freq[i] + self.freq[i + 1];
            let mut k = j;
            while f < self.freq[k - 1] {
                k -= 1;
            }
            self.freq.copy_within(k..j, k + 1);
            self.freq[k] = f;
            self.son.copy_within(k..j, k + 1);
            self.son[k] = i;
            i += 2;
        }
        for i in 0..T {
            let k = self.son[i];
            self.parent[k] = i;
            if k < T {
                self.parent[k + 1] = i;
            }
        }
    }

    /// Count one more `c`, keeping the tree in order of frequency.
    fn update(&mut self, c: usize) {
        if self.freq[ROOT] == MAX_FREQ {
            self.rebuild();
        }
        let mut c = self.parent[c + T];
        loop {
            self.freq[c] += 1;
            let k = self.freq[c];
            if k > self.freq[c + 1] {
                let mut l = c + 1;
                while k > self.freq[l + 1] {
                    l += 1;
                }
                self.freq[c] = self.freq[l];
                self.freq[l] = k;
                let (i, j) = (self.son[c], self.son[l]);
                self.parent[i] = l;
                if i < T {
                    self.parent[i + 1] = l;
                }
                self.son[l] = i;
                self.parent[j] = c;
                if j < T {
                    self.parent[j + 1] = c;
                }
                self.son[c] = j;
                c = l;
            }
            c = self.parent[c];
            if c == 0 {
                return;
            }
        }
    }
}

/// The last 2048 bytes as search trees, to find the longest match.
struct Dict {
    text: [u8; N + F - 1],
    dad: [usize; N + 1],
    lson: [usize; N + 1],
    rson: [usize; N + 257],
    len: usize,
    pos: usize,
}

impl Dict {
    fn new() -> Dict {
        Dict {
            text: [b' '; N + F - 1],
            dad: [NIL; N + 1],
            lson: [NIL; N + 1],
            rson: [NIL; N + 257],
            len: 0,
            pos: 0,
        }
    }

    fn insert(&mut self, r: usize) {
        let mut p = N + 1 + self.text[r] as usize;
        self.rson[r] = NIL;
        self.lson[r] = NIL;
        self.len = 0;
        let mut right = true;
        loop {
            let side: &mut [usize] = if right { &mut self.rson } else { &mut self.lson };
            if side[p] == NIL {
                side[p] = r;
                self.dad[r] = p;
                return;
            }
            p = side[p];
            let i = (1..F)
                .find(|&i| self.text[r + i] != self.text[p + i])
                .unwrap_or(F);
            right = i == F || self.text[r + i] >= self.text[p + i];
            if i > THRESHOLD {
                let back = (r.wrapping_sub(p) & (N - 1)).wrapping_sub(1);
                if i > self.len {
                    self.pos = back;
                    self.len = i;
                    if i >= F {
                        break;
                    }
                } else if i == self.len && back < self.pos {
                    self.pos = back;
                }
            }
        }
        // the same 60 bytes: the newer takes the older's place
        self.dad[r] = self.dad[p];
        self.lson[r] = self.lson[p];
        self.rson[r] = self.rson[p];
        self.dad[self.lson[p]] = r;
        self.dad[self.rson[p]] = r;
        let d = self.dad[p];
        if self.rson[d] == p {
            self.rson[d] = r;
        } else {
            self.lson[d] = r;
        }
        self.dad[p] = NIL;
    }

    fn delete(&mut self, p: usize) {
        if self.dad[p] == NIL {
            return;
        }
        let q = if self.rson[p] == NIL {
            self.lson[p]
        } else if self.lson[p] == NIL {
            self.rson[p]
        } else {
            let mut q = self.lson[p];
            if self.rson[q] != NIL {
                while self.rson[q] != NIL {
                    q = self.rson[q];
                }
                self.rson[self.dad[q]] = self.lson[q];
                self.dad[self.lson[q]] = self.dad[q];
                self.lson[q] = self.lson[p];
                self.dad[self.lson[p]] = q;
            }
            self.rson[q] = self.rson[p];
            self.dad[self.rson[p]] = q;
            q
        };
        self.dad[q] = self.dad[p];
        let d = self.dad[p];
        if self.rson[d] == p {
            self.rson[d] = q;
        } else {
            self.lson[d] = q;
        }
        self.dad[p] = NIL;
    }
}

#[derive(Default)]
struct Bits {
    out: Vec<u8>,
    acc: u32,
    n: u32,
}

impl Bits {
    /// The top `len` bits of the 16-bit `code`.
    fn put(&mut self, len: u32, code: u32) {
        for i in 0..len {
            self.acc = self.acc << 1 | (code >> (15 - i) & 1);
            self.n += 1;
            if self.n == 8 {
                self.out.push(self.acc as u8);
                self.acc = 0;
                self.n = 0;
            }
        }
    }
}

fn put_char(tree: &mut Tree, bits: &mut Bits, c: usize) {
    let mut path = Vec::with_capacity(32);
    let mut k = tree.parent[c + T];
    while k != ROOT {
        path.push(k & 1);
        k = tree.parent[k];
    }
    for &b in path.iter().rev() {
        bits.put(1, (b as u32) << 15);
    }
    tree.update(c);
}

/// Compress, in the B2 form.
pub fn compress(data: &[u8]) -> Vec<u8> {
    let mut bits = Bits::default();
    if !data.is_empty() {
        let mut tree = Tree::new();
        let mut d = Dict::new();
        let (mut s, mut r) = (0, N - F);
        let mut len = data.len().min(F);
        d.text[r..r + len].copy_from_slice(&data[..len]);
        let mut rest = data[len..].iter();
        for i in 1..=F {
            d.insert(r - i);
        }
        d.insert(r);
        while len > 0 {
            let found = d.len.min(len);
            let took = if found <= THRESHOLD {
                put_char(&mut tree, &mut bits, d.text[r] as usize);
                1
            } else {
                put_char(&mut tree, &mut bits, 255 - THRESHOLD + found);
                let i = d.pos >> 6;
                bits.put(P_LEN[i] as u32, (P_CODE[i] as u32) << 8);
                bits.put(6, ((d.pos & 0x3f) as u32) << 10);
                found
            };
            for _ in 0..took {
                d.delete(s);
                match rest.next() {
                    Some(&c) => {
                        d.text[s] = c;
                        if s < F - 1 {
                            d.text[s + N] = c;
                        }
                    }
                    None => len -= 1,
                }
                s = (s + 1) & (N - 1);
                r = (r + 1) & (N - 1);
                if len > 0 {
                    d.insert(r);
                }
            }
        }
        while bits.n > 0 {
            bits.put(1, 0);
        }
    }
    let size = (data.len() as u32).to_le_bytes();
    let mut out = crc16(&[&size, &bits.out]).to_le_bytes().to_vec();
    out.extend(size);
    out.extend(bits.out);
    out
}

struct Input<'a> {
    data: &'a [u8],
    at: usize,
}

impl Input<'_> {
    fn bits(&mut self, n: usize) -> Result<usize, String> {
        let mut v = 0;
        for _ in 0..n {
            let b = self.data.get(self.at / 8).ok_or("compressed message cut short")?;
            v = v << 1 | (b >> (7 - self.at % 8) & 1) as usize;
            self.at += 1;
        }
        Ok(v)
    }
}

/// Expand the B2 form; refuses a wrong CRC and anything that says it is longer than `max` bytes.
pub fn expand(data: &[u8], max: usize) -> Result<Vec<u8>, String> {
    if data.len() < 6 {
        return Err("compressed message too short".into());
    }
    let (crc, body) = data.split_at(2);
    if crc16(&[body]) != u16::from_le_bytes([crc[0], crc[1]]) {
        return Err("compressed message damaged (CRC)".into());
    }
    let size = u32::from_le_bytes([body[0], body[1], body[2], body[3]]) as usize;
    if size > max {
        return Err(format!("message too large ({size} bytes)"));
    }
    let mut inp = Input { data: &body[4..], at: 0 };
    let mut tree = Tree::new();
    let mut text = [b' '; N];
    let mut r = N - F;
    let mut out = Vec::with_capacity(size);
    while out.len() < size {
        let mut c = tree.son[ROOT];
        while c < T {
            c = tree.son[c + inp.bits(1)?];
        }
        c -= T;
        tree.update(c);
        if c < 256 {
            out.push(c as u8);
            text[r] = c as u8;
            r = (r + 1) & (N - 1);
            continue;
        }
        let top = inp.bits(8)?;
        let more = D_LEN[top] as usize - 2;
        let low = (top << more | inp.bits(more)?) & 0x3f;
        let back = ((D_CODE[top] as usize) << 6 | low) + 1;
        let from = (r + N - back) & (N - 1);
        for k in 0..c - 255 + THRESHOLD {
            let b = text[(from + k) & (N - 1)];
            out.push(b);
            text[r] = b;
            r = (r + 1) & (N - 1);
        }
    }
    if out.len() != size {
        return Err("compressed message damaged (length)".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &[u8] = include_bytes!("../../tests/winlink/gettysburg.txt");
    const LZH: &[u8] = include_bytes!("../../tests/winlink/gettysburg.txt.lzh");

    #[test]
    fn the_reference_file_both_ways() {
        assert_eq!(expand(LZH, 10_000).unwrap(), TEXT);
        assert_eq!(compress(TEXT), LZH);
    }

    #[test]
    fn everything_comes_back() {
        let mut x = 1u32;
        let mut noise = |n: usize, m: u32| -> Vec<u8> {
            (0..n)
                .map(|_| {
                    x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                    ((x >> 16) % m) as u8
                })
                .collect()
        };
        let mut all = vec![vec![], vec![0], b"  ".to_vec(), vec![b' '; 5000], vec![7; 61]];
        for n in [1, 2, 59, 60, 61, 2047, 2048, 2049, 70_000] {
            all.push(noise(n, 256));
            all.push(noise(n, 3));
        }
        for d in all {
            assert_eq!(expand(&compress(&d), 100_000).unwrap(), d, "{} bytes", d.len());
        }
    }

    #[test]
    fn damage_is_noticed_and_never_panics() {
        for i in 0..LZH.len() {
            let mut d = LZH.to_vec();
            d[i] ^= 0x10;
            assert!(expand(&d, 10_000).is_err());
            // the same damage with a CRC that fits: any answer will do, but no crash
            let crc = crc16(&[&d[2..]]).to_le_bytes();
            d[..2].copy_from_slice(&crc);
            let _ = expand(&d, 10_000);
            let _ = expand(&LZH[..i], 10_000);
        }
        assert!(expand(LZH, 100).is_err());
    }

    /// Reference files too large to keep here: a folder of `x` and `x.lzh`.
    #[test]
    fn more_reference_files() {
        let Some(dir) = std::env::var_os("DISPATCH_LZHUF_FILES") else { return };
        let mut n = 0;
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            let Some(plain) = p.to_str().unwrap().strip_suffix(".lzh") else { continue };
            let (z, d) = (std::fs::read(&p).unwrap(), std::fs::read(plain).unwrap());
            assert!(expand(&z, 1 << 20).unwrap() == d, "{plain}");
            assert!(compress(&d) == z, "{plain}: compressed differently");
            n += 1;
        }
        assert!(n > 0);
    }
}
