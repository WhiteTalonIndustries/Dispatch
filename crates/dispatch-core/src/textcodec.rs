//! Text codec v1 (spec 5.4, Annex C): static order-2 / order-1 model, 32-bit arithmetic coder,
//! public word dictionary with click markers U+E000 (lower), U+E001 (Capitalised), U+E002 (UPPER).

use std::collections::HashMap;

pub const NSYM: usize = 99;
pub const LF: usize = 95;
pub const EOT: usize = 96;
pub const ESC: usize = 97;
pub const WORD: usize = 98;
pub const TOTAL: u64 = 1 << 15;
const CASE_CUM: [u64; 4] = [0, 2, 3, 4];
const CASE_TOTAL: u64 = 4;
const TOP: u64 = (1 << 32) - 1;
const HALF: u64 = 1 << 31;
const QTR: u64 = 1 << 30;
pub const CLICK: [char; 3] = ['\u{E000}', '\u{E001}', '\u{E002}'];

/// Token payload: raw byte after ESC, (index, case) after WORD.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Extra {
    None,
    Byte(u8),
    Word(usize, usize),
}

pub type Token = (usize, Extra);

pub struct Dictionary {
    pub words: Vec<String>, // upper case
    pub codes: Vec<String>, // 4-digit public codes
    pub freq: Vec<u64>,
    cum: Vec<u64>,
    index: HashMap<String, usize>,
    code_index: HashMap<String, usize>,
    phrases: Vec<String>, // multi-word entries, longest first
    pub min_len: usize,   // encoder policy: shortest typed single word matched
}

pub struct Model {
    o1: Vec<Vec<u64>>,                     // cumulative rows, NSYM + 1 entries
    o2: HashMap<(usize, usize), Vec<u64>>, // cumulative rows
    pub dict: Dictionary,
}

fn cumulative(row: &[u64]) -> Vec<u64> {
    let mut c = vec![0u64; row.len() + 1];
    for (i, v) in row.iter().enumerate() {
        c[i + 1] = c[i] + v;
    }
    assert_eq!(c[row.len()], TOTAL, "model row must sum to 32768");
    assert!(row.iter().all(|&v| v >= 1));
    c
}

impl Model {
    /// Parse a model file in the Annex C format.
    pub fn parse(text: &str) -> Model {
        let lines: Vec<&str> = text
            .lines()
            .map(|l| l.split('#').next().unwrap().trim_end())
            .filter(|l| !l.trim().is_empty())
            .collect();
        let nw: usize = lines[0].split_whitespace().nth(1).unwrap().parse().unwrap();
        let (mut words, mut codes, mut freq) = (Vec::new(), Vec::new(), Vec::new());
        for l in &lines[1..1 + nw] {
            let mut it = l.splitn(4, ' ');
            let _i = it.next();
            codes.push(it.next().unwrap().to_string());
            freq.push(it.next().unwrap().parse::<u64>().unwrap());
            words.push(it.next().unwrap().to_string());
        }
        let mut k = 1 + nw;
        assert!(lines[k].starts_with("O1"));
        let o1: Vec<Vec<u64>> = lines[k + 1..k + 1 + NSYM]
            .iter()
            .map(|l| {
                cumulative(
                    &l.split_whitespace()
                        .map(|v| v.parse().unwrap())
                        .collect::<Vec<u64>>(),
                )
            })
            .collect();
        k += 1 + NSYM;
        assert!(lines[k].starts_with("O2"));
        let n2: usize = lines[k].split_whitespace().nth(1).unwrap().parse().unwrap();
        let mut o2 = HashMap::new();
        for l in &lines[k + 1..k + 1 + n2] {
            let (head, body) = l.split_once(':').unwrap();
            let mut h = head.split_whitespace().map(|v| v.parse::<usize>().unwrap());
            let (a, b) = (h.next().unwrap(), h.next().unwrap());
            o2.insert(
                (a, b),
                cumulative(
                    &body
                        .split_whitespace()
                        .map(|v| v.parse().unwrap())
                        .collect::<Vec<u64>>(),
                ),
            );
        }
        Model {
            o1,
            o2,
            dict: Dictionary::new(words, codes, freq, 4),
        }
    }

    /// The frozen v1 model (Annex C).
    pub fn v1() -> Model {
        Model::parse(include_str!("../data/textmodel_v1.txt"))
    }

    fn cum(&self, a: usize, b: usize) -> &[u64] {
        self.o2.get(&(a, b)).map(|v| &v[..]).unwrap_or(&self.o1[b])
    }
}

impl Dictionary {
    pub fn new(
        words: Vec<String>,
        codes: Vec<String>,
        freq: Vec<u64>,
        min_len: usize,
    ) -> Dictionary {
        let words: Vec<String> = words.into_iter().map(|w| w.to_ascii_uppercase()).collect();
        let cum = cumulative(&freq);
        let index = words
            .iter()
            .enumerate()
            .map(|(i, w)| (w.clone(), i))
            .collect();
        let code_index = codes
            .iter()
            .enumerate()
            .map(|(i, c)| (c.clone(), i))
            .collect();
        let mut phrases: Vec<String> = words.iter().filter(|w| w.contains(' ')).cloned().collect();
        phrases.sort_by_key(|p| std::cmp::Reverse(p.len())); // stable, longest first
        Dictionary {
            words,
            codes,
            freq,
            cum,
            index,
            code_index,
            phrases,
            min_len,
        }
    }

    pub fn index_of(&self, word: &str) -> Option<usize> {
        self.index.get(&word.to_ascii_uppercase()).copied()
    }

    pub fn index_of_code(&self, code: &str) -> Option<usize> {
        self.code_index.get(code).copied()
    }
}

/// lower / Capitalised / UPPER form of a dictionary entry.
pub fn cased(word: &str, case: usize) -> String {
    match case {
        0 => word.to_ascii_lowercase(),
        1 => {
            let l = word.to_ascii_lowercase();
            let mut c = l.chars();
            match c.next() {
                Some(f) => f.to_ascii_uppercase().to_string() + c.as_str(),
                None => String::new(),
            }
        }
        _ => word.to_ascii_uppercase(),
    }
}

fn case_code(text: &str, word: &str) -> Option<usize> {
    (0..3).find(|&k| text == cased(word, k))
}

fn is_alpha(c: char) -> bool {
    c.is_ascii_alphabetic()
}

#[derive(Debug, PartialEq)]
pub enum CodecError {
    UnknownCode(String),
}

/// Compose-buffer text -> tokens (encoder policy of spec 5.4.1).
pub fn to_tokens(text: &str, d: &Dictionary) -> Result<Vec<Token>, CodecError> {
    let ch: Vec<char> = text.chars().collect();
    let n = ch.len();
    let mut toks = Vec::new();
    let mut i = 0;
    while i < n {
        let c = ch[i];
        if let Some(case) = CLICK.iter().position(|&m| m == c) {
            let code: String = ch[i + 1..(i + 5).min(n)].iter().collect();
            let idx = d
                .index_of_code(&code)
                .ok_or(CodecError::UnknownCode(code))?;
            toks.push((WORD, Extra::Word(idx, case)));
            i += 5;
            continue;
        }
        if !d.words.is_empty() && is_alpha(c) && (i == 0 || !is_alpha(ch[i - 1])) {
            let mut hit: Option<(usize, usize, usize)> = None;
            for ph in &d.phrases {
                let l = ph.chars().count();
                if i + l <= n && (i + l == n || !is_alpha(ch[i + l])) {
                    let seg: String = ch[i..i + l].iter().collect();
                    if let Some(cc) = case_code(&seg, ph) {
                        hit = Some((l, d.index[ph], cc));
                        break;
                    }
                }
            }
            if hit.is_none() {
                let mut j = i;
                while j < n && is_alpha(ch[j]) {
                    j += 1;
                }
                let w: String = ch[i..j].iter().collect();
                if let Some(idx) = d.index_of(&w) {
                    if w.len() >= d.min_len {
                        if let Some(cc) = case_code(&w, &d.words[idx]) {
                            hit = Some((j - i, idx, cc));
                        }
                    }
                }
            }
            if let Some((l, idx, cc)) = hit {
                toks.push((WORD, Extra::Word(idx, cc)));
                i += l;
                continue;
            }
        }
        let o = c as u32;
        if (32..=126).contains(&o) {
            toks.push(((o - 32) as usize, Extra::None));
        } else if c == '\n' {
            toks.push((LF, Extra::None));
        } else if c == '\t' {
            toks.push((0, Extra::None));
        } else if c != '\r' {
            let mut buf = [0u8; 4];
            for &b in c.encode_utf8(&mut buf).as_bytes() {
                toks.push((ESC, Extra::Byte(b)));
            }
        }
        i += 1;
    }
    Ok(toks)
}

/// Tokens -> text. With `markers`, dictionary entries are written as click marker + code.
pub fn from_tokens(toks: &[Token], d: &Dictionary, markers: bool) -> String {
    let mut out: Vec<u8> = Vec::new();
    for &(s, p) in toks {
        match p {
            Extra::Byte(b) => out.push(b),
            Extra::Word(idx, case) => {
                if markers {
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(CLICK[case].encode_utf8(&mut buf).as_bytes());
                    out.extend_from_slice(d.codes[idx].as_bytes());
                } else {
                    out.extend_from_slice(cased(&d.words[idx], case).as_bytes());
                }
            }
            Extra::None => {
                if s == LF {
                    out.push(b'\n')
                } else {
                    out.push((s + 32) as u8)
                }
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn next_ctx(a: usize, b: usize, s: usize, p: Extra, d: &Dictionary) -> (usize, usize) {
    if let Extra::Word(idx, case) = p {
        let ws: Vec<usize> = cased(&d.words[idx], case)
            .bytes()
            .map(|c| c as usize - 32)
            .collect();
        let l = ws.len();
        if l >= 2 {
            return (ws[l - 2], ws[l - 1]);
        }
        return (b, ws[l - 1]);
    }
    let _ = a;
    (b, s)
}

struct Encoder {
    low: u64,
    high: u64,
    pending: usize,
    bits: Vec<u8>,
}

impl Encoder {
    fn emit(&mut self, b: u8) {
        self.bits.push(b);
        for _ in 0..self.pending {
            self.bits.push(1 - b);
        }
        self.pending = 0;
    }
    fn encode(&mut self, lo: u64, hi: u64, total: u64) {
        let rng = self.high - self.low + 1;
        self.high = self.low + rng * hi / total - 1;
        self.low += rng * lo / total;
        loop {
            if self.high < HALF {
                self.emit(0);
            } else if self.low >= HALF {
                self.emit(1);
                self.low -= HALF;
                self.high -= HALF;
            } else if self.low >= QTR && self.high < HALF + QTR {
                self.pending += 1;
                self.low -= QTR;
                self.high -= QTR;
            } else {
                break;
            }
            self.low *= 2;
            self.high = 2 * self.high + 1;
        }
    }
    fn finish(mut self) -> Vec<u8> {
        self.pending += 1;
        let b = if self.low < QTR { 0 } else { 1 };
        self.emit(b);
        self.bits
    }
}

struct Decoder<'a> {
    bits: &'a [u8],
    pos: usize,
    low: u64,
    high: u64,
    value: u64,
}

impl<'a> Decoder<'a> {
    fn new(bits: &'a [u8]) -> Decoder<'a> {
        let mut d = Decoder {
            bits,
            pos: 0,
            low: 0,
            high: TOP,
            value: 0,
        };
        for _ in 0..32 {
            d.value = 2 * d.value + d.next_bit();
        }
        d
    }
    fn next_bit(&mut self) -> u64 {
        let b = self.bits.get(self.pos).copied().unwrap_or(0) as u64;
        self.pos += 1;
        b
    }
    fn decode(&mut self, total: u64, cum: Option<&[u64]>) -> usize {
        let rng = self.high - self.low + 1;
        let scaled = ((self.value - self.low + 1) * total - 1) / rng;
        let (s, lo, hi) = match cum {
            None => (scaled as usize, scaled, scaled + 1),
            Some(c) => {
                let s = c.partition_point(|&v| v <= scaled) - 1;
                (s, c[s], c[s + 1])
            }
        };
        self.high = self.low + rng * hi / total - 1;
        self.low += rng * lo / total;
        loop {
            if self.high < HALF {
            } else if self.low >= HALF {
                self.value -= HALF;
                self.low -= HALF;
                self.high -= HALF;
            } else if self.low >= QTR && self.high < HALF + QTR {
                self.value -= QTR;
                self.low -= QTR;
                self.high -= QTR;
            } else {
                break;
            }
            self.low *= 2;
            self.high = 2 * self.high + 1;
            self.value = 2 * self.value + self.next_bit();
        }
        s
    }
}

/// Compose-buffer text -> coded bits (without padding).
pub fn encode_text(text: &str, m: &Model) -> Result<Vec<u8>, CodecError> {
    let d = &m.dict;
    let mut enc = Encoder {
        low: 0,
        high: TOP,
        pending: 0,
        bits: Vec::new(),
    };
    let (mut a, mut b) = (LF, LF);
    let mut toks = to_tokens(text, d)?;
    toks.push((EOT, Extra::None));
    for (s, p) in toks {
        let c = m.cum(a, b);
        enc.encode(c[s], c[s + 1], TOTAL);
        match p {
            Extra::Byte(v) => enc.encode(v as u64, v as u64 + 1, 256),
            Extra::Word(idx, case) => {
                enc.encode(d.cum[idx], d.cum[idx + 1], TOTAL);
                enc.encode(CASE_CUM[case], CASE_CUM[case + 1], CASE_TOTAL);
            }
            Extra::None => {}
        }
        let nc = next_ctx(a, b, s, p, d);
        a = nc.0;
        b = nc.1;
    }
    Ok(enc.finish())
}

/// Coded bits (padding allowed) -> text; with `markers`, the compose-buffer form.
pub fn decode_bits(bits: &[u8], m: &Model, markers: bool) -> String {
    let d = &m.dict;
    let mut dec = Decoder::new(bits);
    let (mut a, mut b) = (LF, LF);
    let mut toks = Vec::new();
    for _ in 0..2000 {
        let s = dec.decode(TOTAL, Some(m.cum(a, b)));
        if s == EOT {
            break;
        }
        let p = match s {
            ESC => Extra::Byte(dec.decode(256, None) as u8),
            WORD => {
                let idx = dec.decode(TOTAL, Some(&d.cum));
                let case = dec.decode(CASE_TOTAL, Some(&CASE_CUM));
                Extra::Word(idx, case)
            }
            _ => Extra::None,
        };
        toks.push((s, p));
        let nc = next_ctx(a, b, s, p, d);
        a = nc.0;
        b = nc.1;
    }
    from_tokens(&toks, d, markers)
}

/// What the receiver shows for compose-buffer text (markers replaced by the words).
pub fn display(text: &str, d: &Dictionary) -> Result<String, CodecError> {
    Ok(from_tokens(&to_tokens(text, d)?, d, false))
}

/// Compose-buffer text as a receiver reproduces it with markers (every dictionary word marked).
pub fn canonical(text: &str, d: &Dictionary) -> Result<String, CodecError> {
    Ok(from_tokens(&to_tokens(text, d)?, d, true))
}

/// Compose-buffer form of a clicked entry.
pub fn clicked(d: &Dictionary, word: &str, case: usize) -> Option<String> {
    d.index_of(word)
        .map(|i| format!("{}{}", CLICK[case], d.codes[i]))
}

/// Longest prefix of `text` that codes into `body_bits` bits.
pub fn max_prefix(text: &str, m: &Model, body_bits: usize) -> Result<String, CodecError> {
    let ch: Vec<char> = text.chars().collect();
    let (mut lo, mut hi) = (0usize, ch.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let s: String = ch[..mid].iter().collect();
        if encode_text(&s, m)?.len() <= body_bits {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    Ok(ch[..lo].iter().collect())
}

/// Split text into parts that each fit `body_bits` (spec 5.7); parts join by concatenation.
pub fn split_message(
    text: &str,
    m: &Model,
    body_bits: usize,
    max_parts: usize,
) -> Result<Vec<String>, String> {
    let mut parts = Vec::new();
    let mut rest: Vec<char> = text.chars().collect();
    while !rest.is_empty() {
        let r: String = rest.iter().collect();
        let p: Vec<char> = max_prefix(&r, m, body_bits)
            .map_err(|e| format!("{:?}", e))?
            .chars()
            .collect();
        let mut take = p.len();
        if take < rest.len() {
            if let Some(k) = p.iter().rposition(|&c| c == ' ') {
                if k > 0 {
                    take = k;
                }
            }
        }
        if take == 0 {
            return Err("a single character does not fit the body".into());
        }
        parts.push(rest[..take].iter().collect());
        rest.drain(..take);
    }
    if parts.len() > max_parts {
        return Err(format!(
            "message needs {} parts, limit {}",
            parts.len(),
            max_parts
        ));
    }
    Ok(parts)
}
