// SPDX-License-Identifier: GPL-3.0-or-later
//! FT8: 15 s slots, 79 symbols of 160 ms (12.64 s), 8-GFSK (BT 2) with 6.25 Hz tone spacing,
//! three 7x7 Costas sync arrays (symbols 0, 36, 72), LDPC (174, 91) carrying 77 message bits and
//! a CRC-14. Interoperable with WSJT-X; the code tables come from ft8_lib (MIT, Karlis Goba).
//!
//! The receiver follows ft8_lib's approach: a spectrogram with 2x time and 2x frequency
//! oversampling, Costas sync scores against neighbouring cells, max-log bit likelihoods,
//! sum-product LDPC decoding and a CRC check.

pub mod message;
mod tables;

use dispatch_core::fft::{Fft, C};
use dispatch_core::special::erf;
use dispatch_core::FS;
pub use message::{pack, unpack, CallHash, Payload};
use tables::{GENERATOR, MN, NM, NUM_ROWS};

pub const COSTAS: [u8; 7] = [3, 1, 4, 0, 6, 5, 2];
pub const GRAY: [u8; 8] = [0, 1, 3, 2, 5, 6, 4, 7];
pub const NN: usize = 79; // symbols
pub const ND: usize = 58; // data symbols
pub const NSPS: usize = 1920; // samples per symbol at 12 kHz
pub const TONE_HZ: f64 = 6.25;
pub const SLOT_S: f64 = 15.0;
const BT: f64 = 2.0;
pub(crate) const LDPC_ITERS: usize = 25;
const MAX_CANDIDATES: usize = 200;
const MIN_SCORE_DB: f32 = 2.0;

/// CRC-14 (polynomial 0x2757) of the first `nbits` bits of `bytes`, MSB first.
pub fn crc14(bytes: &[u8], nbits: usize) -> u16 {
    let mut r: u16 = 0;
    for i in 0..nbits {
        if i % 8 == 0 {
            r ^= (bytes[i / 8] as u16) << 6;
        }
        r = if r & 0x2000 != 0 {
            (r << 1) ^ 0x2757
        } else {
            r << 1
        };
    }
    r & 0x3fff
}

/// 77-bit payload -> 91 bits (payload + CRC-14 over the payload zero-extended to 82 bits), as 12
/// bytes MSB first.
pub(crate) fn add_crc(p: &Payload) -> [u8; 12] {
    let mut a = [0u8; 12];
    a[..10].copy_from_slice(p);
    a[9] &= 0xf8;
    let c = crc14(&a, 82);
    a[9] |= (c >> 11) as u8;
    a[10] = (c >> 3) as u8;
    a[11] = (c << 5) as u8;
    a
}

fn bit(bytes: &[u8], i: usize) -> u8 {
    (bytes[i / 8] >> (7 - i % 8)) & 1
}

/// 91 information bits (12 bytes) -> 174 codeword bits (one per byte).
pub fn ldpc_encode(a91: &[u8; 12]) -> [u8; 174] {
    let mut cw = [0u8; 174];
    for (i, c) in cw.iter_mut().take(91).enumerate() {
        *c = bit(a91, i);
    }
    for (r, g) in GENERATOR.iter().enumerate() {
        let s: u32 = (0..12).map(|j| (a91[j] & g[j]).count_ones()).sum();
        cw[91 + r] = (s & 1) as u8;
    }
    cw
}

/// Number of unsatisfied parity checks.
fn ldpc_check(cw: &[u8; 174]) -> usize {
    (0..83)
        .filter(|&m| {
            (0..NUM_ROWS[m] as usize)
                .map(|k| cw[NM[m][k] as usize - 1])
                .fold(0, |a, b| a ^ b)
                == 1
        })
        .count()
}

/// Sum-product decoding. `llr[i] > 0` favours bit 1 (ft8_lib's convention). Returns the hard
/// decision and the number of unsatisfied checks.
pub fn ldpc_decode(llr: &[f32; 174], iters: usize) -> ([u8; 174], usize) {
    let mut tov = [[0f32; 3]; 174];
    let mut toc = [[0f32; 7]; 83];
    let mut best = ([0u8; 174], 83);
    for _ in 0..iters {
        let mut plain = [0u8; 174];
        for n in 0..174 {
            plain[n] = (llr[n] + tov[n][0] + tov[n][1] + tov[n][2] > 0.0) as u8;
        }
        if plain.iter().all(|&b| b == 0) {
            break;
        }
        let e = ldpc_check(&plain);
        if e < best.1 {
            best = (plain, e);
            if e == 0 {
                break;
            }
        }
        for m in 0..83 {
            for k in 0..NUM_ROWS[m] as usize {
                let n = NM[m][k] as usize - 1;
                let mut t = llr[n];
                for j in 0..3 {
                    if MN[n][j] as usize - 1 != m {
                        t += tov[n][j];
                    }
                }
                toc[m][k] = (-t / 2.0).tanh();
            }
        }
        for n in 0..174 {
            for j in 0..3 {
                let m = MN[n][j] as usize - 1;
                let mut t = 1.0f32;
                for k in 0..NUM_ROWS[m] as usize {
                    if NM[m][k] as usize - 1 != n {
                        t *= toc[m][k];
                    }
                }
                tov[n][j] = -2.0 * t.clamp(-0.999_999, 0.999_999).atanh();
            }
        }
    }
    best
}

/// Payload -> 79 channel tones (0-7).
pub fn tones(p: &Payload) -> [u8; NN] {
    let cw = ldpc_encode(&add_crc(p));
    let mut t = [0u8; NN];
    let mut k = 0;
    for (i, v) in t.iter_mut().enumerate() {
        *v = match i {
            0..=6 => COSTAS[i],
            36..=42 => COSTAS[i - 36],
            72..=78 => COSTAS[i - 72],
            _ => {
                let b = cw[k] << 2 | cw[k + 1] << 1 | cw[k + 2];
                k += 3;
                GRAY[b as usize]
            }
        };
    }
    t
}

/// GFSK audio (unit amplitude, 12 kHz) of 79 tones with tone 0 at `f0_hz`, as WSJT-X's
/// gen_ft8wave: BT 2 Gaussian frequency pulses and cosine ramps over the first and last 1/8
/// symbol.
pub fn modulate(t: &[u8; NN], f0_hz: f64) -> Vec<f64> {
    reference(t, f0_hz).iter().map(|z| z.im).collect()
}

/// The complex (analytic) form of `modulate`: its imaginary part is the audio.
fn reference(t: &[u8; NN], f0_hz: f64) -> Vec<C> {
    let k = std::f64::consts::PI * (2.0 / 2f64.ln()).sqrt();
    let pulse: Vec<f64> = (0..3 * NSPS)
        .map(|i| {
            let tt = (i as f64 - 1.5 * NSPS as f64) / NSPS as f64;
            0.5 * (erf(k * BT * (tt + 0.5)) - erf(k * BT * (tt - 0.5)))
        })
        .collect();
    let n = NN * NSPS;
    // instantaneous frequency over NN + 2 symbol slots; symbol j is centred in slot j + 1
    let mut f = vec![f0_hz; (NN + 2) * NSPS];
    for (j, &tone) in t.iter().enumerate() {
        for (i, p) in pulse.iter().enumerate() {
            f[j * NSPS + i] += TONE_HZ * tone as f64 * p;
        }
    }
    // dummy symbols before and after keep the first and last tones steady (as gen_ft8wave)
    for i in 0..2 * NSPS {
        f[i] += TONE_HZ * t[0] as f64 * pulse[NSPS + i];
        f[NN * NSPS + i] += TONE_HZ * t[NN - 1] as f64 * pulse[i];
    }
    let mut phase = 0.0f64;
    let mut x = Vec::with_capacity(n);
    for v in &f[NSPS..NSPS + n] {
        x.push(C::cis(phase));
        phase += 2.0 * std::f64::consts::PI * v / FS as f64;
    }
    let r = NSPS / 8;
    for i in 0..r {
        let w = 0.5 * (1.0 - (std::f64::consts::PI * i as f64 / r as f64).cos());
        x[i] = x[i].scale(w);
        x[n - 1 - i] = x[n - 1 - i].scale(w);
    }
    x
}

/// x[s0 + i] conj(z[i]) summed over blocks of 64 samples: frequency offsets of a few Hz turn the
/// phase by under 0.2 rad within a block, so correlations at small offsets can use the sums.
fn block_sums(x: &[f64], z: &[C], s0: isize) -> Vec<C> {
    z.chunks(64)
        .enumerate()
        .map(|(b, ch)| {
            ch.iter().enumerate().fold(C::ZERO, |acc, (i, zi)| {
                let k = s0 + (64 * b + i) as isize;
                if k >= 0 && (k as usize) < x.len() {
                    acc + zi.conj().scale(x[k as usize])
                } else {
                    acc
                }
            })
        })
        .collect()
}

fn correlate_blocks(p: &[C], df: f64) -> f64 {
    let w = -2.0 * std::f64::consts::PI * df * 64.0 / FS as f64;
    p.iter()
        .enumerate()
        .fold(C::ZERO, |a, (b, v)| a + *v * C::cis(w * (b as f64 + 0.5)))
        .norm_sqr()
}

/// Remove a decoded signal from `x` (WSJT-X style): fit its start and frequency finely, then
/// its slowly varying complex amplitude, and subtract.
fn subtract(x: &mut [f64], t: &[u8; NN], f0: f64, s0: isize) {
    let z = reference(t, f0);
    // fine search: +-96 samples, +-1.6 Hz, then +-12 samples, +-0.2 Hz
    let mut best = (0.0, s0, 0.0);
    for (span, ds, fspan, dfs) in [(96isize, 24isize, 1.6, 0.4), (24, 6, 0.4, 0.1)] {
        let (c_s, c_f) = (best.1, best.2);
        let mut ss = -span;
        while ss <= span {
            let p = block_sums(x, &z, c_s + ss);
            let mut ff = -fspan;
            while ff <= fspan + 1e-9 {
                let c = correlate_blocks(&p, c_f + ff);
                if c > best.0 {
                    best = (c, c_s + ss, c_f + ff);
                }
                ff += dfs;
            }
            ss += ds;
        }
    }
    let (_, s0, df) = best;
    let w = 2.0 * std::f64::consts::PI * df / FS as f64;
    let n = z.len();
    let zr: Vec<C> = z
        .iter()
        .enumerate()
        .map(|(i, v)| *v * C::cis(w * i as f64))
        .collect();
    // amplitude: low-pass of x conj(z) with a cos^2 window of 4000 samples (as subtractft8)
    let prod: Vec<C> = (0..n)
        .map(|i| {
            let k = s0 + i as isize;
            if k >= 0 && (k as usize) < x.len() {
                zr[i].conj().scale(x[k as usize])
            } else {
                C::ZERO
            }
        })
        .collect();
    let nf = 4000usize;
    let win: Vec<f64> = (0..nf)
        .map(|j| {
            (std::f64::consts::PI * (j as f64 + 0.5) / nf as f64)
                .sin()
                .powi(2)
        })
        .collect();
    let wsum: f64 = win.iter().sum();
    // prefix sums would be faster; a strided direct convolution is enough here
    let stride = 16;
    let mut amp_coarse = Vec::with_capacity(n / stride + 2);
    for c in (0..n + stride).step_by(stride) {
        let mut acc = C::ZERO;
        let mut ws = 0.0;
        for (j, wj) in win.iter().enumerate().step_by(4) {
            let i = c as isize + j as isize - (nf / 2) as isize;
            if i >= 0 && (i as usize) < n {
                acc = acc + prod[i as usize].scale(*wj);
                ws += wj;
            }
        }
        let _ = wsum;
        amp_coarse.push(if ws > 0.0 {
            acc.scale(2.0 / ws)
        } else {
            C::ZERO
        });
    }
    for i in 0..n {
        let k = s0 + i as isize;
        if k < 0 || k as usize >= x.len() {
            continue;
        }
        let a = i / stride;
        let fr = (i % stride) as f64 / stride as f64;
        let amp =
            amp_coarse[a].scale(1.0 - fr) + amp_coarse[(a + 1).min(amp_coarse.len() - 1)].scale(fr);
        x[k as usize] -= (amp * zr[i]).re;
    }
}

/// Pack and modulate a message.
pub fn encode(text: &str, f0_hz: f64, h: &mut CallHash) -> Result<Vec<f64>, String> {
    Ok(modulate(&tones(&pack(text, h)?), f0_hz))
}

/// A decoded FT8 message.
#[derive(Clone, Debug, PartialEq)]
pub struct Decode {
    pub text: String,
    pub freq_hz: f64, // audio frequency of tone 0
    pub dt_s: f64,    // start time relative to 0.5 s into the window (WSJT-X "DT")
    pub snr_db: f64,  // estimate, dB in 2500 Hz
    pub payload: Payload,
}

/// Spectrogram in dB: [block][time_sub][freq_sub][bin], blocks of one symbol, 6.25 Hz bins.
pub(crate) struct Waterfall {
    mag: Vec<f32>,
    pub(crate) blocks: usize,
    pub(crate) bins: usize,
}

impl Waterfall {
    pub(crate) fn new(x: &[f64], max_hz: f64) -> Waterfall {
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
                // frame of two symbols centred on the symbol that starts at b*NSPS + ts*NSPS/2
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
pub(crate) struct Cand {
    pub(crate) score: f32,
    pub(crate) t: isize, // block
    pub(crate) ts: usize,
    pub(crate) f: usize, // bin
    pub(crate) fs: usize,
}

/// Costas sync score: each sync cell against its neighbours in frequency and time (dB).
pub(crate) fn sync_score(w: &Waterfall, c: &Cand, costas: &[[u8; 7]; 3]) -> f32 {
    let (mut s, mut n) = (0.0f32, 0);
    for m in 0..3 {
        for (k, &tone) in costas[m].iter().enumerate() {
            let b = c.t + (36 * m + k) as isize;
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
            if sm < 7 {
                s += v - w.at(b, c.ts, c.fs, c.f + sm + 1);
                n += 1;
            }
            if k > 0 && b > 0 {
                s += v - w.at(b - 1, c.ts, c.fs, c.f + sm);
                n += 1;
            }
            if k + 1 < 7 && b + 1 < w.blocks {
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

/// The strongest sync candidates, best first.
pub(crate) fn candidates(w: &Waterfall, lo_hz: f64, costas: &[[u8; 7]; 3]) -> Vec<Cand> {
    let lo = (lo_hz / TONE_HZ) as usize;
    let mut cands: Vec<Cand> = Vec::new();
    for ts in 0..2 {
        for fs in 0..2 {
            for t in -10..20isize {
                for f in lo..w.bins.saturating_sub(8) {
                    let mut c = Cand {
                        score: 0.0,
                        t,
                        ts,
                        f,
                        fs,
                    };
                    c.score = sync_score(w, &c, costas);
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

fn max4(a: f32, b: f32, c: f32, d: f32) -> f32 {
    a.max(b).max(c.max(d))
}

/// Max-log bit likelihoods of the 58 data symbols; `map[j]` is the tone that carries bits j.
pub(crate) fn likelihoods(w: &Waterfall, c: &Cand, map: &[u8; 8]) -> [f32; 174] {
    let mut l = [0f32; 174];
    for k in 0..ND {
        let sym = k + if k < 29 { 7 } else { 14 };
        let b = c.t + sym as isize;
        if b < 0 || b as usize >= w.blocks {
            continue;
        }
        let s2: [f32; 8] =
            std::array::from_fn(|j| w.at(b as usize, c.ts, c.fs, c.f + map[j] as usize));
        l[3 * k] = max4(s2[4], s2[5], s2[6], s2[7]) - max4(s2[0], s2[1], s2[2], s2[3]);
        l[3 * k + 1] = max4(s2[2], s2[3], s2[6], s2[7]) - max4(s2[0], s2[1], s2[4], s2[5]);
        l[3 * k + 2] = max4(s2[1], s2[3], s2[5], s2[7]) - max4(s2[0], s2[2], s2[4], s2[6]);
    }
    let n = 174.0;
    let sum: f32 = l.iter().sum();
    let sum2: f32 = l.iter().map(|v| v * v).sum();
    let var = (sum2 - sum * sum / n) / n;
    let g = (24.0 / var.max(1e-12)).sqrt();
    l.iter_mut().for_each(|v| *v *= g);
    l
}

/// Rough SNR in 2500 Hz: the decoded tones against the median cell of the band around them.
pub(crate) fn snr_estimate(w: &Waterfall, c: &Cand, t: &[u8; NN]) -> f64 {
    let mut sig = 0.0f64;
    let mut cnt = 0;
    let mut noise = Vec::new();
    for (j, &tone) in t.iter().enumerate() {
        let b = c.t + j as isize;
        if b < 0 || b as usize >= w.blocks {
            continue;
        }
        let b = b as usize;
        sig += 10f64.powf(w.at(b, c.ts, c.fs, c.f + tone as usize) as f64 / 10.0);
        cnt += 1;
        for k in c.f.saturating_sub(8)..(c.f + 16).min(w.bins) {
            if k < c.f || k >= c.f + 8 {
                noise.push(w.at(b, c.ts, c.fs, k) as f64);
            }
        }
    }
    if cnt == 0 || noise.is_empty() {
        return -30.0;
    }
    noise.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = 10f64.powf(noise[noise.len() / 2] / 10.0) / 2f64.ln(); // median of exp. -> mean
    let s = (sig / cnt as f64 - n).max(n * 1e-3);
    // a 6.25 Hz cell against 2500 Hz, Hann window equivalent noise bandwidth 1.5 bins
    (10.0 * (s / n).log10() - 10.0 * (2500.0 / (TONE_HZ * 1.5)).log10()).clamp(-30.0, 30.0)
}

/// Decode every FT8 signal in a slot of audio (12 kHz; the slot starts at sample 0, so a signal
/// sent on time starts at 0.5 s). `h` collects callsigns for hashed calls.
pub fn decode(x: &[f64], h: &mut CallHash) -> Vec<Decode> {
    decode_band(x, 200.0, 3000.0, h)
}

/// As `decode`, for tone 0 between `lo_hz` and `hi_hz`. Up to three passes: after each, the
/// signals decoded are subtracted and the residual is searched again.
pub fn decode_band(x: &[f64], lo_hz: f64, hi_hz: f64, h: &mut CallHash) -> Vec<Decode> {
    let mut res = x.to_vec();
    let mut all: Vec<Decode> = Vec::new();
    for _ in 0..3 {
        let new = decode_pass(&res, lo_hz, hi_hz, h, &all);
        if new.is_empty() {
            break;
        }
        for d in &new {
            let s0 = ((d.dt_s + 0.5) * FS as f64).round() as isize;
            subtract(&mut res, &tones(&d.payload), d.freq_hz, s0);
        }
        all.extend(new);
    }
    all
}

fn decode_pass(
    x: &[f64],
    lo_hz: f64,
    hi_hz: f64,
    h: &mut CallHash,
    have: &[Decode],
) -> Vec<Decode> {
    let w = Waterfall::new(x, hi_hz + 8.0 * TONE_HZ);
    let cands = candidates(&w, lo_hz, &[COSTAS; 3]);
    let mut out: Vec<Decode> = Vec::new();
    for c in &cands {
        let l = likelihoods(&w, c, &GRAY);
        let (cw, errors) = ldpc_decode(&l, LDPC_ITERS);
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
        p.copy_from_slice(&a91[..10]);
        p[9] &= 0xf8;
        if out.iter().chain(have).any(|d| d.payload == p) {
            continue;
        }
        let Some(text) = unpack(&p, h) else { continue };
        let start = c.t * NSPS as isize + (c.ts * NSPS / 2) as isize;
        out.push(Decode {
            snr_db: snr_estimate(&w, c, &tones(&p)),
            text,
            freq_hz: (2 * c.f + c.fs) as f64 * TONE_HZ / 2.0,
            dt_s: start as f64 / FS as f64 - 0.5,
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
    fn codewords_satisfy_every_check() {
        let mut h = CallHash::new();
        for m in [
            "CQ KQ4TGD FM16",
            "W1AW KQ4TGD -12",
            "HELLO WORLD",
            "CQ PJ4/K1ABC",
        ] {
            let p = pack(m, &mut h).unwrap();
            assert_eq!(ldpc_check(&ldpc_encode(&add_crc(&p))), 0, "{m}");
        }
    }

    #[test]
    fn tones_start_and_end_with_costas() {
        let t = tones(&pack("CQ KQ4TGD FM16", &mut CallHash::new()).unwrap());
        assert_eq!(&t[0..7], &COSTAS);
        assert_eq!(&t[36..43], &COSTAS);
        assert_eq!(&t[72..79], &COSTAS);
        assert!(t.iter().all(|&v| v < 8));
    }

    #[test]
    fn several_signals_in_noise() {
        let mut h = CallHash::new();
        let msgs = [
            ("CQ KQ4TGD FM16", 600.0, 0.5),
            ("W1AW KQ4TGD -12", 1234.0, 0.8),
            ("TNX 73 GL", 1890.0, 0.3),
        ];
        let mut x = vec![0.0; 15 * FS];
        for (m, f, t0) in msgs {
            let a = encode(m, f, &mut h).unwrap();
            let s = (t0 * FS as f64) as usize;
            for (i, v) in a.iter().enumerate() {
                x[s + i] += v;
            }
        }
        add_noise(&mut x, -15.0, &mut Rng::new(8));
        let mut rx = CallHash::new();
        let d = decode(&x, &mut rx);
        for (m, f, t0) in msgs {
            let got = d
                .iter()
                .find(|d| d.text == m)
                .unwrap_or_else(|| panic!("{m} not decoded: {d:?}"));
            assert!((got.freq_hz - f).abs() < 3.2, "{m}: {} Hz", got.freq_hz);
            assert!((got.dt_s - (t0 - 0.5)).abs() < 0.1, "{m}: dt {}", got.dt_s);
            assert!((got.snr_db + 15.0).abs() < 4.0, "{m}: snr {}", got.snr_db);
        }
        assert_eq!(d.len(), 3, "{d:?}");
    }
}
