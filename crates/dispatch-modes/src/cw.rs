// SPDX-License-Identifier: GPL-3.0-or-later
//! CW (Morse) as an audio tone: on the air through the transmitter's upper sideband, the
//! carrier comes out at dial + tone, keyed (like fldigi's CW over a sound card).
//!
//! Receiving: the audio is mixed down at the tone and summed coherently over a sliding half
//! dit, every 5 ms (a filter 20 to 65 Hz wide, narrower for slower sending); the noise floor and the peak over the last 2 s give
//! the keying threshold (with
//! hysteresis), and the dit length comes from the recent marks (about half of them are dits in
//! ordinary text), so the speed follows the sender.

use dispatch_core::FS;
use std::collections::VecDeque;

/// Envelope samples are this many audio samples apart (5 ms).
const BLOCK: usize = FS / 200;
const BLOCK_S: f64 = BLOCK as f64 / FS as f64;

/// Morse for characters (prosigns: AR "+", BT "=", KN "(", SK and BK as "<SK>", "<BK>").
pub const TABLE: &[(&str, &str)] = &[
    ("A", ".-"),
    ("B", "-..."),
    ("C", "-.-."),
    ("D", "-.."),
    ("E", "."),
    ("F", "..-."),
    ("G", "--."),
    ("H", "...."),
    ("I", ".."),
    ("J", ".---"),
    ("K", "-.-"),
    ("L", ".-.."),
    ("M", "--"),
    ("N", "-."),
    ("O", "---"),
    ("P", ".--."),
    ("Q", "--.-"),
    ("R", ".-."),
    ("S", "..."),
    ("T", "-"),
    ("U", "..-"),
    ("V", "...-"),
    ("W", ".--"),
    ("X", "-..-"),
    ("Y", "-.--"),
    ("Z", "--.."),
    ("0", "-----"),
    ("1", ".----"),
    ("2", "..---"),
    ("3", "...--"),
    ("4", "....-"),
    ("5", "....."),
    ("6", "-...."),
    ("7", "--..."),
    ("8", "---.."),
    ("9", "----."),
    (".", ".-.-.-"),
    (",", "--..--"),
    ("?", "..--.."),
    ("/", "-..-."),
    ("=", "-...-"),
    ("+", ".-.-."),
    ("-", "-....-"),
    ("(", "-.--."),
    (")", "-.--.-"),
    ("'", ".----."),
    (":", "---..."),
    ("\"", ".-..-."),
    ("@", ".--.-."),
    ("!", "-.-.--"),
    ("<SK>", "...-.-"),
    ("<BK>", "-...-.-"),
    ("<AR>", ".-.-."),
    ("<BT>", "-...-"),
    ("<KN>", "-.--."),
];

fn code_of(c: &str) -> Option<&'static str> {
    TABLE.iter().find(|(k, _)| *k == c).map(|(_, v)| *v)
}

fn char_of(code: &str) -> Option<&'static str> {
    // the first entry with this code: plain characters come before prosign spellings
    TABLE.iter().find(|(_, v)| *v == code).map(|(k, _)| *k)
}

/// The text as Morse elements: '.', '-', ' ' between characters, '/' between words.
/// Characters with no Morse are left out; "<AR>" and the like are prosigns.
pub fn to_morse(text: &str) -> String {
    let up = text.to_ascii_uppercase();
    let mut out = String::new();
    for (wi, word) in up.split_whitespace().enumerate() {
        if wi > 0 {
            out.push('/');
        }
        let mut first = true;
        let mut rest = word;
        while !rest.is_empty() {
            let (tok, n) = match rest.find('>') {
                Some(e) if rest.starts_with('<') => (&rest[..=e], e + 1),
                _ => {
                    let n = rest.chars().next().map_or(1, char::len_utf8);
                    (&rest[..n], n)
                }
            };
            rest = &rest[n..];
            if let Some(c) = code_of(tok) {
                if !first {
                    out.push(' ');
                }
                out.push_str(c);
                first = false;
            }
        }
    }
    out
}

/// Keyed tone at `hz` (unit amplitude, 12 kHz) sending `text` at `wpm` (PARIS: a dit is
/// 1.2 / wpm s), with 5 ms raised-cosine edges.
pub fn modulate(text: &str, hz: f64, wpm: f64) -> Vec<f64> {
    let dit = (1.2 / wpm.clamp(5.0, 60.0) * FS as f64).round() as usize;
    // keying: (on, units)
    let mut keys: Vec<(bool, usize)> = Vec::new();
    for e in to_morse(text).chars() {
        match e {
            '.' | '-' => {
                if matches!(keys.last(), Some((true, _))) {
                    keys.push((false, 1));
                }
                keys.push((true, if e == '.' { 1 } else { 3 }));
            }
            ' ' => keys.push((false, 3)),
            '/' => keys.push((false, 7)),
            _ => {}
        }
    }
    keys.push((false, 3));
    let edge = FS / 200;
    let mut x = Vec::new();
    let w = 2.0 * std::f64::consts::PI * hz / FS as f64;
    for (on, units) in keys {
        let n = units * dit;
        let s0 = x.len();
        for i in 0..n {
            let a = if !on {
                0.0
            } else if i < edge {
                0.5 * (1.0 - (std::f64::consts::PI * i as f64 / edge as f64).cos())
            } else if i >= n - edge {
                0.5 * (1.0 - (std::f64::consts::PI * (n - i) as f64 / edge as f64).cos())
            } else {
                1.0
            };
            x.push(a * (w * (s0 + i) as f64).sin());
        }
    }
    x
}

/// A CW receiver at one tone.
pub struct Rx {
    pub hz: f64,
    phase: f64,
    acc: (f64, f64),
    n: usize,
    /// The last few 5 ms sums, summed again for the envelope.
    sums: VecDeque<(f64, f64)>,
    floor: f64,
    peak: f64,
    /// Recent envelope, for the floor and peak.
    hist: VecDeque<f64>,
    count: usize,
    on: bool,
    /// Blocks in the current state.
    run: usize,
    /// Recent mark lengths, blocks.
    recent: VecDeque<usize>,
    /// Dit length, blocks.
    dit: f64,
    /// How much longer marks look than they were sent (and spaces shorter), blocks: the
    /// filter's rise and fall against the thresholds.
    bias: f64,
    /// Elements of the character being received.
    code: String,
    /// A word space was already written for this gap.
    spaced: bool,
    /// Something was decoded since the last word space.
    any: bool,
}

impl Rx {
    pub fn new(hz: f64) -> Rx {
        Rx {
            hz,
            phase: 0.0,
            acc: (0.0, 0.0),
            n: 0,
            sums: VecDeque::new(),
            floor: 1.0,
            peak: 0.0,
            hist: VecDeque::new(),
            count: 0,
            on: false,
            run: 0,
            recent: VecDeque::new(),
            dit: 12.0, // 20 WPM
            bias: 0.0,
            code: String::new(),
            spaced: true,
            any: false,
        }
    }

    /// The sending speed as measured, words per minute.
    pub fn wpm(&self) -> f64 {
        1.2 / (self.dit * BLOCK_S)
    }

    /// Is the tone keyed now (and above the squelch)?
    pub fn keyed(&self) -> bool {
        self.on
    }

    /// Add audio; returns the text completed.
    pub fn push(&mut self, x: &[f64]) -> String {
        let mut out = String::new();
        let w = 2.0 * std::f64::consts::PI * self.hz / FS as f64;
        for &v in x {
            self.acc.0 += v * self.phase.cos();
            self.acc.1 += v * self.phase.sin();
            self.phase = (self.phase + w) % (2.0 * std::f64::consts::PI);
            self.n += 1;
            if self.n == BLOCK {
                self.sums.push_back(self.acc);
                // the window follows the speed: half a dit, 15 to 50 ms
                let k = (self.dit / 2.0).round().clamp(3.0, 10.0) as usize;
                while self.sums.len() > k {
                    self.sums.pop_front();
                }
                let (i, q) = self
                    .sums
                    .iter()
                    .fold((0.0, 0.0), |a, s| (a.0 + s.0, a.1 + s.1));
                let m = i.hypot(q) / (self.sums.len() * BLOCK) as f64;
                self.acc = (0.0, 0.0);
                self.n = 0;
                self.block(m, &mut out);
            }
        }
        out
    }

    fn block(&mut self, m: f64, out: &mut String) {
        // noise floor and signal peak from the last 2 s of envelope: the 20th percentile is
        // noise (key-up is about half of CW), 0.53 of the Rayleigh mean; the top is the signal
        self.hist.push_back(m);
        if self.hist.len() > 400 {
            self.hist.pop_front();
        }
        self.count += 1;
        if self.count.is_multiple_of(2) && self.hist.len() >= 40 {
            let mut v: Vec<f64> = self.hist.iter().copied().collect();
            v.sort_by(|a, b| a.partial_cmp(b).unwrap());
            self.floor = v[v.len() / 5] / 0.53;
            // the peak from the last half second, so a signal opens the gate quickly
            let mut r: Vec<f64> = self.hist.iter().rev().take(100).copied().collect();
            r.sort_by(|a, b| a.partial_cmp(b).unwrap());
            self.peak = r[r.len() * 9 / 10].max(v[v.len() * 19 / 20]);
        }
        let e = m;
        let span = self.peak - self.floor;
        let open = self.hist.len() >= 40 && self.peak > 3.0 * self.floor;
        let now_on = if self.on {
            open && e > self.floor + 0.35 * span
        } else {
            open && e > self.floor + 0.6 * span
        };
        if now_on == self.on {
            self.run += 1;
            if !self.on {
                self.gap(out);
            }
            return;
        }
        let len = self.run;
        self.on = now_on;
        self.run = 1;
        if now_on {
            // a space ended
            self.spaced = false;
        } else {
            // a mark ended: drop clicks shorter than a third of a dit
            if (len as f64) < (self.dit / 3.0).max(3.0) {
                return;
            }
            self.note(len);
            self.code
                .push(if (len as f64) < 2.0 * self.dit + self.bias { '.' } else { '-' });
        }
    }

    /// In a space: end the character after 2 dits, write a word space after 5.
    fn gap(&mut self, out: &mut String) {
        let r = self.run as f64;
        if r > 2.0 * self.dit - self.bias && !self.code.is_empty() {
            let c = std::mem::take(&mut self.code);
            match char_of(&c) {
                Some(ch) => out.push_str(ch),
                None if c.len() >= 8 && c.chars().all(|e| e == '.') => out.push_str("<HH>"),
                None => out.push('*'),
            }
            self.any = true;
        }
        if r > 5.0 * self.dit - self.bias && !self.spaced && self.any {
            out.push(' ');
            self.spaced = true;
            self.any = false;
        }
    }

    /// Learn the dit from a mark of `len` blocks: about half the marks of ordinary text are
    /// dits, so a quarter of the way up the recent ones is a dit. (Spaces are not used: the
    /// filter lengthens marks and shortens spaces.)
    fn note(&mut self, len: usize) {
        if len > 200 {
            return; // a long pause or a tune-up carrier
        }
        self.recent.push_back(len);
        if self.recent.len() > 20 {
            self.recent.pop_front();
        }
        if self.recent.len() >= 6 {
            let mut v: Vec<usize> = self.recent.iter().copied().collect();
            v.sort_unstable();
            let q = v[v.len() / 4] as f64;
            // dits are the marks near that, dahs the longer ones: a dah is 2 units longer than
            // a dit whatever the filter does, so with both the unit and the bias follow
            let mean = |it: &mut dyn Iterator<Item = f64>| {
                let (s, n) = it.fold((0.0, 0), |a, l| (a.0 + l, a.1 + 1));
                (n > 0).then(|| s / n as f64)
            };
            let all = || v.iter().map(|&l| l as f64);
            let d1 = mean(&mut all().filter(|&l| l < 2.0 * q)).unwrap_or(q);
            let (d, bias) = match mean(&mut all().filter(|&l| l >= 2.0 * q)) {
                Some(d3) => {
                    let u = (d3 - d1) / 2.0;
                    (u, (d1 - u).clamp(-u / 2.0, u / 2.0))
                }
                None => (d1, self.bias),
            };
            self.bias = 0.7 * self.bias + 0.3 * bias;
            self.dit = (0.7 * self.dit + 0.3 * d).clamp(4.0, 48.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dispatch_core::channel::{add_noise, Rng};

    #[test]
    fn morse_of_text() {
        assert_eq!(to_morse("cq de k1"), "-.-. --.-/-.. ./-.- .----");
        assert_eq!(to_morse("73 <SK>"), "--... ...--/...-.-");
    }

    fn copy(wpm: f64, snr_db: f64) -> (String, f64) {
        let text = "CQ CQ DE KQ4TGD KQ4TGD PSE K";
        let mut x = vec![0.0; FS];
        x.extend(modulate(text, 700.0, wpm));
        x.extend(vec![0.0; FS]);
        // snr in 2500 Hz, as the digital modes count it
        add_noise(&mut x, snr_db, &mut Rng::new(11));
        let mut rx = Rx::new(700.0);
        let got: String = x.chunks(1500).map(|c| rx.push(c)).collect();
        (got, rx.wpm())
    }

    #[test]
    fn copies_at_several_speeds() {
        for wpm in [12.0, 20.0, 30.0] {
            let (got, est) = copy(wpm, 0.0);
            assert!(
                got.contains("CQ DE KQ4TGD KQ4TGD PSE K"),
                "{wpm} WPM: {got:?}"
            );
            assert!((est - wpm).abs() < wpm * 0.25, "{wpm} WPM measured {est}");
        }
    }

    #[test]
    fn copies_a_weak_signal() {
        let (got, _) = copy(18.0, -5.0);
        assert!(got.contains("KQ4TGD"), "{got:?}");
    }
}
