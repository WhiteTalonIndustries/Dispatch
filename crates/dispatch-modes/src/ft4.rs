// SPDX-License-Identifier: GPL-3.0-or-later
//! FT4: 7.5 s slots, 103 symbols of 48 ms (plus a ramp symbol at each end, 5.04 s in all),
//! 4-GFSK (BT 1) with 20.833 Hz tone spacing, four 4x4 Costas sync arrays (symbols 0, 33, 66,
//! 99), and the same LDPC (174, 91), CRC-14 and 77-bit messages as FT8. The message bits are
//! XORed with a fixed sequence before the CRC (so a CQ is not a long run of zeros).
//! Interoperable with WSJT-X; constants as in ft8_lib (MIT, Karlis Goba), waveform as WSJT-X's
//! gen_ft4wave.

use crate::ft8::{add_crc, crc14, ldpc_decode, ldpc_encode, pack, unpack, CallHash};
use crate::ft8::{Payload, LDPC_ITERS};
use dispatch_core::fft::{Fft, C};
use dispatch_core::special::erf;
use dispatch_core::FS;

pub const COSTAS: [[u8; 4]; 4] = [[0, 1, 3, 2], [1, 0, 2, 3], [2, 3, 1, 0], [3, 2, 0, 1]];
pub const GRAY: [u8; 4] = [0, 1, 3, 2];
pub const XOR: [u8; 10] = [0x4A, 0x5E, 0x89, 0xB4, 0xB0, 0x8A, 0x79, 0x55, 0xBE, 0x28];
pub const NN: usize = 103; // symbols, without the two ramp symbols
pub const ND: usize = 87;
pub const NSPS: usize = 576; // 48 ms at 12 kHz
pub const TONE_HZ: f64 = FS as f64 / NSPS as f64; // 20.833 Hz
pub const SLOT_S: f64 = 7.5;
/// The waveform's length in samples: the symbols and a ramp symbol at each end.
pub const NWAVE: usize = (NN + 2) * NSPS;
const BT: f64 = 1.0;
const MAX_CANDIDATES: usize = 120;
const MIN_SCORE_DB: f32 = 2.0;

/// The 103 channel tones (0..3) of a payload.
pub fn tones(p: &Payload) -> [u8; NN] {
    let mut px = *p;
    for (b, x) in px.iter_mut().zip(XOR) {
        *b ^= x;
    }
    let cw = ldpc_encode(&add_crc(&px));
    let mut t = [0u8; NN];
    let mut k = 0;
    for (i, v) in t.iter_mut().enumerate() {
        *v = match i {
            0..=3 => COSTAS[0][i],
            33..=36 => COSTAS[1][i - 33],
            66..=69 => COSTAS[2][i - 66],
            99..=102 => COSTAS[3][i - 99],
            _ => {
                let b = cw[k] << 1 | cw[k + 1];
                k += 2;
                GRAY[b as usize]
            }
        };
    }
    t
}

/// GFSK audio (unit amplitude, 12 kHz) with tone 0 at `f0_hz`: `NWAVE` samples, the first and
/// last symbol periods ramping up and down (WSJT-X gen_ft4wave).
pub fn modulate(t: &[u8; NN], f0_hz: f64) -> Vec<f64> {
    let k = std::f64::consts::PI * (2.0 / 2f64.ln()).sqrt();
    let pulse: Vec<f64> = (0..3 * NSPS)
        .map(|i| {
            let tt = (i as f64 - 1.5 * NSPS as f64) / NSPS as f64;
            0.5 * (erf(k * BT * (tt + 0.5)) - erf(k * BT * (tt - 0.5)))
        })
        .collect();
    // frequency over NN + 2 symbol periods; symbol j is centred in period j + 1
    let mut f = vec![f0_hz; NWAVE];
    for (j, &tone) in t.iter().enumerate() {
        for (i, p) in pulse.iter().enumerate() {
            f[j * NSPS + i] += TONE_HZ * tone as f64 * p;
        }
    }
    // the ramp symbols carry the first and last tones
    for i in 0..2 * NSPS {
        f[i] += TONE_HZ * t[0] as f64 * pulse[NSPS + i];
        f[NN * NSPS + i] += TONE_HZ * t[NN - 1] as f64 * pulse[i];
    }
    let mut phase = 0.0f64;
    let mut x: Vec<f64> = f
        .iter()
        .map(|v| {
            let s = phase.sin();
            phase += 2.0 * std::f64::consts::PI * v / FS as f64;
            s
        })
        .collect();
    for i in 0..NSPS {
        let w = 0.5 * (1.0 - (std::f64::consts::PI * i as f64 / NSPS as f64).cos());
        x[i] *= w;
        x[NWAVE - 1 - i] *= w;
    }
    x
}

/// Pack and modulate a message.
pub fn encode(text: &str, f0_hz: f64, h: &mut CallHash) -> Result<Vec<f64>, String> {
    Ok(modulate(&tones(&pack(text, h)?), f0_hz))
}

/// A decoded FT4 message.
#[derive(Clone, Debug, PartialEq)]
pub struct Decode {
    pub text: String,
    /// Audio frequency of tone 0.
    pub freq_hz: f64,
    /// Start of the first symbol relative to 0.5 s + one ramp symbol into the slot.
    pub dt_s: f64,
    /// Estimate, dB in 2500 Hz.
    pub snr_db: f64,
    pub payload: Payload,
}

/// Spectrogram in dB: [block][time_sub][freq_sub][bin], blocks of one symbol, bins of a tone.
struct Waterfall {
    mag: Vec<f32>,
    blocks: usize,
    bins: usize,
}

impl Waterfall {
    fn new(x: &[f64], max_hz: f64) -> Waterfall {
        let nfft = 2 * NSPS;
        let fft = Fft::new(nfft);
        let win: Vec<f64> = (0..nfft)
            .map(|i| {
                let s = (std::f64::consts::PI * i as f64 / nfft as f64).sin();
                s * s * 2.0 / nfft as f64
            })
            .collect();
        let blocks = x.len() / NSPS;
        let bins = (max_hz / TONE_HZ) as usize;
        let mut mag = vec![-120f32; blocks * 4 * bins];
        for b in 0..blocks {
            for ts in 0..2 {
                let c = (b * NSPS + ts * NSPS / 2 + NSPS / 2) as isize;
                let buf: Vec<C> = (0..nfft)
                    .map(|i| {
                        let k = c - NSPS as isize + i as isize;
                        let v = if k >= 0 && (k as usize) < x.len() {
                            x[k as usize]
                        } else {
                            0.0
                        };
                        C::new(v * win[i], 0.0)
                    })
                    .collect();
                let f = fft.forward(&buf);
                for fs in 0..2 {
                    for k in 0..bins {
                        let p = f[2 * k + fs].norm_sqr();
                        mag[((b * 2 + ts) * 2 + fs) * bins + k] =
                            (10.0 * (1e-12 + p).log10()) as f32;
                    }
                }
            }
        }
        Waterfall { mag, blocks, bins }
    }

    #[inline]
    fn at(&self, block: usize, ts: usize, fs: usize, bin: usize) -> f32 {
        self.mag[((block * 2 + ts) * 2 + fs) * self.bins + bin]
    }
}

#[derive(Clone, Copy, Debug)]
struct Cand {
    score: f32,
    t: isize, // block of symbol 0
    ts: usize,
    f: usize,
    fs: usize,
}

fn sync_score(w: &Waterfall, c: &Cand) -> f32 {
    let (mut s, mut n) = (0.0f32, 0);
    for m in 0..4 {
        for (k, &tone) in COSTAS[m].iter().enumerate() {
            let b = c.t + (33 * m + k) as isize;
            if b < 0 {
                continue;
            }
            if b as usize >= w.blocks {
                break;
            }
            let b = b as usize;
            let sm = tone as usize;
            let v = w.at(b, c.ts, c.fs, c.f + sm);
            if sm > 0 {
                s += v - w.at(b, c.ts, c.fs, c.f + sm - 1);
                n += 1;
            }
            if sm < 3 {
                s += v - w.at(b, c.ts, c.fs, c.f + sm + 1);
                n += 1;
            }
            if k > 0 && b > 0 {
                s += v - w.at(b - 1, c.ts, c.fs, c.f + sm);
                n += 1;
            }
            if k + 1 < 4 && b + 1 < w.blocks {
                s += v - w.at(b + 1, c.ts, c.fs, c.f + sm);
                n += 1;
            }
        }
    }
    if n > 0 {
        s / n as f32
    } else {
        0.0
    }
}

fn candidates(w: &Waterfall, lo_hz: f64) -> Vec<Cand> {
    let lo = (lo_hz / TONE_HZ) as usize;
    // a signal sent on time has symbol 0 at 0.548 s, block 11.4; allow about -1 to +2 s
    let mut cands: Vec<Cand> = Vec::new();
    for ts in 0..2 {
        for fs in 0..2 {
            for t in -10..55isize {
                for f in lo..w.bins.saturating_sub(4) {
                    let mut c = Cand {
                        score: 0.0,
                        t,
                        ts,
                        f,
                        fs,
                    };
                    c.score = sync_score(w, &c);
                    if c.score >= MIN_SCORE_DB {
                        cands.push(c);
                    }
                }
            }
        }
    }
    cands.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap());
    cands.truncate(MAX_CANDIDATES);
    cands
}

fn likelihoods(w: &Waterfall, c: &Cand) -> [f32; 174] {
    let mut l = [0f32; 174];
    for k in 0..ND {
        let sym = k + if k < 29 {
            4
        } else if k < 58 {
            8
        } else {
            12
        };
        let b = c.t + sym as isize;
        if b < 0 || b as usize >= w.blocks {
            continue;
        }
        let s: [f32; 4] =
            std::array::from_fn(|j| w.at(b as usize, c.ts, c.fs, c.f + GRAY[j] as usize));
        l[2 * k] = s[2].max(s[3]) - s[0].max(s[1]);
        l[2 * k + 1] = s[1].max(s[3]) - s[0].max(s[2]);
    }
    let n = 174.0;
    let sum: f32 = l.iter().sum();
    let sum2: f32 = l.iter().map(|v| v * v).sum();
    let var = (sum2 - sum * sum / n) / n;
    let g = (24.0 / var.max(1e-12)).sqrt();
    l.iter_mut().for_each(|v| *v *= g);
    l
}

fn snr_estimate(w: &Waterfall, c: &Cand, t: &[u8; NN]) -> f64 {
    let (mut sig, mut cnt) = (0.0f64, 0);
    let mut noise = Vec::new();
    for (j, &tone) in t.iter().enumerate() {
        let b = c.t + j as isize;
        if b < 0 || b as usize >= w.blocks {
            continue;
        }
        let b = b as usize;
        sig += 10f64.powf(w.at(b, c.ts, c.fs, c.f + tone as usize) as f64 / 10.0);
        cnt += 1;
        for k in c.f.saturating_sub(4)..(c.f + 8).min(w.bins) {
            if k < c.f || k >= c.f + 4 {
                noise.push(w.at(b, c.ts, c.fs, k) as f64);
            }
        }
    }
    if cnt == 0 || noise.is_empty() {
        return -30.0;
    }
    noise.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = 10f64.powf(noise[noise.len() / 2] / 10.0) / 2f64.ln();
    let s = (sig / cnt as f64 - n).max(n * 1e-3);
    (10.0 * (s / n).log10() - 10.0 * (2500.0 / (TONE_HZ * 1.5)).log10()).clamp(-30.0, 30.0)
}

/// Decode every FT4 signal in a slot of audio (12 kHz, the slot starting at sample 0).
pub fn decode(x: &[f64], h: &mut CallHash) -> Vec<Decode> {
    decode_band(x, 200.0, 3000.0, h)
}

/// As `decode`, for tone 0 between `lo_hz` and `hi_hz`.
pub fn decode_band(x: &[f64], lo_hz: f64, hi_hz: f64, h: &mut CallHash) -> Vec<Decode> {
    let w = Waterfall::new(x, hi_hz + 4.0 * TONE_HZ);
    let mut out: Vec<Decode> = Vec::new();
    for c in &candidates(&w, lo_hz) {
        let (cw, errors) = ldpc_decode(&likelihoods(&w, c), LDPC_ITERS);
        if errors != 0 {
            continue;
        }
        let mut a91 = [0u8; 12];
        for (i, &b) in cw.iter().take(91).enumerate() {
            a91[i / 8] |= b << (7 - i % 8);
        }
        let rx_crc = ((a91[9] as u16 & 7) << 11) | ((a91[10] as u16) << 3) | (a91[11] as u16 >> 5);
        let mut chk = a91;
        chk[9] &= 0xf8;
        chk[10] = 0;
        chk[11] = 0;
        if crc14(&chk, 82) != rx_crc {
            continue;
        }
        let mut p: Payload = [0; 10];
        for i in 0..10 {
            p[i] = a91[i] ^ XOR[i];
        }
        p[9] &= 0xf8;
        if out.iter().any(|d| d.payload == p) {
            continue;
        }
        let Some(text) = unpack(&p, h) else { continue };
        let start = c.t * NSPS as isize + (c.ts * NSPS / 2) as isize;
        out.push(Decode {
            snr_db: snr_estimate(&w, c, &tones(&p)),
            text,
            freq_hz: (2 * c.f + c.fs) as f64 * TONE_HZ / 2.0,
            dt_s: start as f64 / FS as f64 - 0.5 - NSPS as f64 / FS as f64,
            payload: p,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use dispatch_core::channel::{add_noise, Rng};

    #[test]
    fn tones_carry_the_costas_arrays() {
        let t = tones(&pack("CQ KQ4TGD FM16", &mut CallHash::new()).unwrap());
        assert_eq!(&t[0..4], &COSTAS[0]);
        assert_eq!(&t[33..37], &COSTAS[1]);
        assert_eq!(&t[66..70], &COSTAS[2]);
        assert_eq!(&t[99..103], &COSTAS[3]);
        assert!(t.iter().all(|&v| v < 4));
        assert_eq!(encode("CQ KQ4TGD FM16", 1000.0, &mut CallHash::new()).unwrap().len(), NWAVE);
    }

    #[test]
    fn two_signals_in_noise() {
        let mut h = CallHash::new();
        let msgs = [("CQ KQ4TGD FM16", 700.0, 0.5), ("W1AW KQ4TGD R-09", 1610.0, 0.7)];
        let mut x = vec![0.0; (SLOT_S * FS as f64) as usize];
        for (m, f, t0) in msgs {
            let a = encode(m, f, &mut h).unwrap();
            let s = (t0 * FS as f64) as usize;
            for (i, v) in a.iter().enumerate() {
                x[s + i] += v;
            }
        }
        add_noise(&mut x, -13.0, &mut Rng::new(3));
        let d = decode(&x, &mut CallHash::new());
        for (m, f, t0) in msgs {
            let got = d
                .iter()
                .find(|d| d.text == m)
                .unwrap_or_else(|| panic!("{m} not decoded: {d:?}"));
            assert!((got.freq_hz - f).abs() < 11.0, "{m}: {} Hz", got.freq_hz);
            assert!((got.dt_s - (t0 - 0.5)).abs() < 0.05, "{m}: dt {}", got.dt_s);
            assert!((got.snr_db + 13.0).abs() < 4.0, "{m}: snr {}", got.snr_db);
        }
        assert_eq!(d.len(), 2, "{d:?}");
    }
}
#[cfg(test)]
mod lib_vector {
    #[test]
    fn same_tones_as_ft8_lib() {
        // ft8_lib gen_ft8 "CQ KQ4TGD FM16" -ft4, without its two ramp symbols
        let want = "0132103311233031310012131003112221023120101003101201100120321123212310232031312020020213302222220023201";
        let t = super::tones(&super::pack("CQ KQ4TGD FM16", &mut super::CallHash::new()).unwrap());
        let got: String = t.iter().map(|v| char::from(b'0' + v)).collect();
        assert_eq!(got, want);
    }
}
