// SPDX-License-Identifier: GPL-3.0-or-later
//! Amateur RTTY: 45.45 baud, 170 Hz shift, ITA2 Baudot (US figures), 1 start bit, 5 data bits
//! (least significant first), 1.5 stop bits. Audio at 12 kHz.
//!
//! Sense: by amateur convention mark is the higher radio frequency. On USB the audio keeps that
//! order (mark above space); on LSB it is inverted, which is why the classic AFSK tones are
//! mark 2125 Hz, space 2295 Hz. [`Params`] takes the audio frequencies, so either works.

use dispatch_core::fft::{Fft, C};
use dispatch_core::FS;

pub const BAUD: f64 = 45.45;
pub const SHIFT_HZ: f64 = 170.0;
const LTRS: u8 = 0x1F;
const FIGS: u8 = 0x1B;

/// Letters shift, indexed by 5-bit code. '\0' marks the shift codes.
const LETTERS: [char; 32] = [
    '\0', 'E', '\n', 'A', ' ', 'S', 'I', 'U', '\r', 'D', 'R', 'J', 'N', 'F', 'C', 'K', 'T', 'Z',
    'L', 'W', 'H', 'Y', 'P', 'Q', 'O', 'B', 'G', '\0', 'M', 'X', 'V', '\0',
];
/// Figures shift (US teleprinter), indexed by 5-bit code. Code 5 is the bell.
const FIGURES: [char; 32] = [
    '\0', '3', '\n', '-', ' ', '\u{7}', '8', '7', '\r', '$', '4', '\'', ',', '!', ':', '(', '5',
    '"', ')', '2', '#', '6', '0', '1', '9', '?', '&', '\0', '.', '/', ';', '\0',
];

/// Audio tones of a signal.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Params {
    pub mark_hz: f64,
    pub space_hz: f64,
    pub baud: f64,
}

impl Params {
    /// Classic AFSK on LSB: mark 2125 Hz, space 2295 Hz.
    pub fn lsb_afsk() -> Params {
        Params {
            mark_hz: 2125.0,
            space_hz: 2295.0,
            baud: BAUD,
        }
    }
    /// USB with the signal centred on `center_hz`: mark above space.
    pub fn usb(center_hz: f64) -> Params {
        Params {
            mark_hz: center_hz + SHIFT_HZ / 2.0,
            space_hz: center_hz - SHIFT_HZ / 2.0,
            baud: BAUD,
        }
    }
    /// Mark and space swapped, for a station sending inverted ("reverse") RTTY.
    pub fn reversed(self) -> Params {
        Params {
            mark_hz: self.space_hz,
            space_hz: self.mark_hz,
            ..self
        }
    }

    pub fn center(&self) -> f64 {
        (self.mark_hz + self.space_hz) / 2.0
    }
}

/// Text -> 5-bit codes with LTRS/FIGS shifts. Lower case is sent as upper case; characters the
/// code cannot carry are dropped. Starts in letters shift; "\n" is sent as CR LF.
pub fn encode_text(text: &str) -> Vec<u8> {
    let mut out = vec![LTRS];
    let mut figs = false;
    let push = |c: char, out: &mut Vec<u8>, figs: &mut bool| {
        let c = c.to_ascii_uppercase();
        if let Some(k) = LETTERS.iter().position(|&l| l == c && l != '\0') {
            let both = FIGURES[k] == c; // space, CR, LF exist in both shifts
            if *figs && !both {
                out.push(LTRS);
                *figs = false;
            }
            out.push(k as u8);
            if c == ' ' {
                *figs = false; // receivers unshift on space; send FIGS again if needed
            }
        } else if let Some(k) = FIGURES.iter().position(|&f| f == c && f != '\0') {
            if !*figs {
                out.push(FIGS);
                *figs = true;
            }
            out.push(k as u8);
        }
    };
    for c in text.chars() {
        if c == '\n' {
            push('\r', &mut out, &mut figs);
            push('\n', &mut out, &mut figs);
        } else {
            push(c, &mut out, &mut figs);
        }
    }
    out
}

/// 5-bit codes -> text, following the shifts. CR is dropped, a space after FIGS unshifts
/// (unshift-on-space, as most amateur software).
pub fn decode_codes(codes: &[u8]) -> String {
    decode_codes_from(codes, &mut false)
}

/// `decode_codes` continuing from a shift state (for a stream decoded in pieces).
pub fn decode_codes_from(codes: &[u8], figs: &mut bool) -> String {
    let mut s = String::new();
    for &k in codes {
        match k & 0x1F {
            LTRS => *figs = false,
            FIGS => *figs = true,
            k => {
                let c = if *figs {
                    FIGURES[k as usize]
                } else {
                    LETTERS[k as usize]
                };
                if c == ' ' {
                    *figs = false;
                }
                if c != '\r' && c != '\0' {
                    s.push(c);
                }
            }
        }
    }
    s
}

/// Audio (unit amplitude, continuous phase) of `text`, with `idle_s` of mark before and after.
pub fn modulate(text: &str, p: &Params, idle_s: f64) -> Vec<f64> {
    // bit stream: idle mark, then per code: start (space), 5 data bits LSB first, 1.5 stop (mark)
    let mut bits: Vec<(bool, f64)> = vec![(true, idle_s * p.baud)];
    for k in encode_text(text) {
        bits.push((false, 1.0));
        for i in 0..5 {
            bits.push(((k >> i) & 1 == 1, 1.0));
        }
        bits.push((true, 1.5));
    }
    bits.push((true, idle_s * p.baud));
    let mut x = Vec::new();
    let mut phase = 0.0f64;
    let mut t_end = 0.0f64; // in bit periods
    let sps = FS as f64 / p.baud;
    for (mark, len) in bits {
        t_end += len;
        let n_end = (t_end * sps).round() as usize;
        let f = if mark { p.mark_hz } else { p.space_hz };
        while x.len() < n_end {
            phase += 2.0 * std::f64::consts::PI * f / FS as f64;
            x.push(phase.sin());
        }
    }
    let r = (0.005 * FS as f64) as usize; // 5 ms ramps
    let n = x.len();
    for i in 0..r.min(n / 2) {
        let w = 0.5 - 0.5 * (std::f64::consts::PI * i as f64 / r as f64).cos();
        x[i] *= w;
        x[n - 1 - i] *= w;
    }
    x
}

/// Mark-minus-space discriminator, normalised to [-1, 1], one value per sample.
fn discriminator(x: &[f64], p: &Params) -> Vec<f64> {
    let n = (FS as f64 / p.baud).round() as usize; // integrate over one bit
    let env = |f: f64| -> Vec<f64> {
        let w = 2.0 * std::f64::consts::PI * f / FS as f64;
        let z: Vec<C> = x
            .iter()
            .enumerate()
            .map(|(i, &v)| C::cis(-w * i as f64).scale(v))
            .collect();
        // moving average of length n (centred), magnitude squared
        let mut acc = C::ZERO;
        let mut out = vec![0.0; x.len()];
        let h = n / 2;
        for i in 0..x.len() + h {
            if i < x.len() {
                acc = acc + z[i];
            }
            if i >= n {
                acc = acc - z[i - n];
            }
            if i >= h && i - h < x.len() {
                out[i - h] = acc.norm_sqr();
            }
        }
        out
    };
    let m = env(p.mark_hz);
    let s = env(p.space_hz);
    m.iter()
        .zip(&s)
        .map(|(&a, &b)| (a - b) / (a + b + 1e-30))
        .collect()
}

/// Decode RTTY at known tones. Returns the text.
pub fn demodulate(x: &[f64], p: &Params) -> String {
    let d = discriminator(x, p);
    let sps = FS as f64 / p.baud;
    let mut codes = Vec::new();
    let mut i = 1usize;
    while (i as f64) + 7.0 * sps < d.len() as f64 {
        // start bit: mark -> space transition
        if d[i - 1] > 0.0 && d[i] <= 0.0 {
            let mid = |b: f64| (i as f64 + (b + 0.5) * sps) as usize;
            if d[mid(0.0)] < 0.0 {
                let mut k = 0u8;
                for b in 0..5 {
                    if d[mid(1.0 + b as f64)] > 0.0 {
                        k |= 1 << b;
                    }
                }
                if d[mid(6.0)] > 0.0 {
                    codes.push(k);
                    i = mid(6.0); // into the stop bit; look for the next start edge
                    continue;
                }
            }
        }
        i += 1;
    }
    decode_codes(&codes)
}

/// RTTY received as a stream: feed audio in pieces of any size, get characters as they complete.
pub struct Rx {
    pub p: Params,
    buf: Vec<f64>,
    figs: bool,
    /// Squelch: the least mean |discriminator| at a character's bit centres (0 = off). Noise
    /// averages about 0.5, a clean signal near 1.
    pub squelch: f64,
    /// Squelch open: the last character passed it.
    open: bool,
    /// A first good character, held until a second confirms a signal.
    pending: Option<u8>,
}

/// Default squelch level for [`Rx`].
pub const SQUELCH: f64 = 0.72;

impl Rx {
    pub fn new(p: Params) -> Rx {
        Rx {
            p,
            buf: Vec::new(),
            figs: false,
            squelch: SQUELCH,
            open: false,
            pending: None,
        }
    }

    /// Add audio; returns the text completed by it.
    pub fn push(&mut self, x: &[f64]) -> String {
        self.buf.extend_from_slice(x);
        let sps = FS as f64 / self.p.baud;
        // the discriminator averages over about a bit: its first and last bit are unreliable
        let margin = sps.ceil() as usize;
        if (self.buf.len() as f64) < 10.0 * sps {
            return String::new();
        }
        let d = discriminator(&self.buf, &self.p);
        let limit = (d.len() - margin) as f64;
        let mut codes = Vec::new();
        let mut i = margin.max(1);
        while (i as f64) + 7.0 * sps < limit {
            if d[i - 1] > 0.0 && d[i] <= 0.0 {
                let mid = |b: f64| (i as f64 + (b + 0.5) * sps) as usize;
                if d[mid(0.0)] < 0.0 {
                    let mut k = 0u8;
                    for b in 0..5 {
                        if d[mid(1.0 + b as f64)] > 0.0 {
                            k |= 1 << b;
                        }
                    }
                    if d[mid(6.0)] > 0.0 {
                        let q = (0..7).map(|b| d[mid(b as f64)].abs()).sum::<f64>() / 7.0;
                        if q >= self.squelch {
                            if self.open {
                                codes.push(k);
                            } else if let Some(first) = self.pending.take() {
                                codes.push(first);
                                codes.push(k);
                                self.open = true;
                            } else {
                                self.pending = Some(k);
                            }
                            i = mid(6.0);
                            continue;
                        }
                        // noise or a broken character: close the squelch
                        self.open = false;
                        self.pending = None;
                    }
                }
            }
            i += 1;
        }
        self.buf.drain(..i.saturating_sub(margin));
        decode_codes_from(&codes, &mut self.figs)
    }
}

/// Find the strongest 170 Hz-shift pair of tones between `lo_hz` and `hi_hz`. Returns its centre
/// frequency, to 1 Hz.
pub fn find_center(x: &[f64], lo_hz: f64, hi_hz: f64) -> Option<f64> {
    let n = 12000usize; // 1 Hz bins
    if x.len() < n {
        return None;
    }
    let fft = Fft::new(n);
    let mut p = vec![0.0f64; n / 2];
    let mut k = 0;
    let mut cnt = 0;
    while k + n <= x.len() {
        let w: Vec<C> = (0..n)
            .map(|i| {
                let h = 0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / n as f64).cos();
                C::new(x[k + i] * h, 0.0)
            })
            .collect();
        let f = fft.forward(&w);
        for (b, v) in p.iter_mut().enumerate() {
            *v += f[b].norm_sqr();
        }
        k += n / 2;
        cnt += 1;
    }
    if cnt == 0 {
        return None;
    }
    // each tone spreads over about +-baud: sum a band around each
    let band = |c: f64| -> f64 {
        let (a, b) = (
            (c - 25.0).max(0.0) as usize,
            ((c + 25.0) as usize).min(n / 2 - 1),
        );
        p[a..=b].iter().sum()
    };
    let mut best = (0.0, 0.0);
    let mut c = lo_hz + SHIFT_HZ / 2.0;
    while c <= hi_hz - SHIFT_HZ / 2.0 {
        let a = band(c - SHIFT_HZ / 2.0);
        let b = band(c + SHIFT_HZ / 2.0);
        let mid = band(c);
        let s = a.min(b) - 0.5 * mid; // both tones present, little energy between them
        if s > best.0 {
            best = (s, c);
        }
        c += 1.0;
    }
    (best.0 > 0.0).then_some(best.1)
}

#[cfg(test)]
mod stream_tests {
    use super::*;

    #[test]
    fn stream_matches_text() {
        let p = Params::usb(1500.0);
        let text = "CQ CQ DE KQ4TGD KQ4TGD FM16 599 73 K";
        let x = modulate(text, &p, 0.5);
        for chunk in [1500usize, 377, 12000] {
            let mut rx = Rx::new(p);
            let got: String = x.chunks(chunk).map(|c| rx.push(c)).collect();
            assert_eq!(got.trim(), text, "chunk {chunk}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dispatch_core::channel::{add_noise, Rng};

    const TEXT: &str = "RYRYRY CQ CQ DE KQ4TGD KQ4TGD PSE K\nTHE QUICK BROWN FOX 1234567890 /?.,-";

    #[test]
    fn code_round_trip() {
        let c = encode_text("ABC 123 DEF");
        assert_eq!(decode_codes(&c), "ABC 123 DEF");
        // CR LF -> LF
        assert_eq!(decode_codes(&encode_text("A\nB")), "A\nB");
        assert_eq!(encode_text("E")[1], 1);
    }

    #[test]
    fn clean_and_noisy_round_trip() {
        for p in [Params::lsb_afsk(), Params::usb(1500.0)] {
            let mut x = modulate(TEXT, &p, 0.5);
            assert_eq!(demodulate(&x, &p), TEXT);
            add_noise(&mut x, 0.0, &mut Rng::new(4)); // 0 dB in 2500 Hz
            assert_eq!(demodulate(&x, &p), TEXT);
        }
    }

    #[test]
    fn finds_the_signal() {
        let p = Params::usb(1234.0);
        let mut x = modulate(TEXT, &p, 1.0);
        add_noise(&mut x, 0.0, &mut Rng::new(5));
        let c = find_center(&x, 300.0, 2700.0).unwrap();
        assert!((c - 1234.0).abs() <= 3.0, "{c}");
        // decoding at the found centre, with its tuning error, still works
        assert_eq!(demodulate(&x, &Params::usb(c)), TEXT);
    }

    #[test]
    fn squelch_quiet_on_noise_open_on_signal() {
        let p = Params::usb(1500.0);
        // 2 minutes of noise alone: at most a few stray characters
        let mut x = vec![0.0; 120 * FS];
        add_noise(&mut x, 0.0, &mut Rng::new(7));
        let mut rx = Rx::new(p);
        let got: String = x.chunks(1500).map(|c| rx.push(c)).collect();
        let n = got.chars().filter(|c| !c.is_whitespace()).count();
        assert!(n <= 3, "{n} chars from noise: {got:?}");
        // a signal at 0 dB in 2500 Hz comes through whole
        let mut x = modulate(TEXT, &p, 0.5);
        add_noise(&mut x, 0.0, &mut Rng::new(8));
        let mut rx = Rx::new(p);
        let got: String = x.chunks(1500).map(|c| rx.push(c)).collect();
        assert_eq!(got.trim(), TEXT);
    }

    #[test]
    fn reverse_swaps_the_tones() {
        let p = Params::usb(1500.0);
        let x = modulate("RYRY TEST", &p.reversed(), 0.5);
        let mut rx = Rx::new(p.reversed());
        let got: String = x.chunks(1500).map(|c| rx.push(c)).collect();
        assert_eq!(got.trim(), "RYRY TEST");
    }
}
