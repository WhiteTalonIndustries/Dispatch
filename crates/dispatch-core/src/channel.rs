//! HF channel simulator for tests and the station simulator (informative; spec 9.1).
//!
//! Watterson model: one or more paths, each with a fixed delay and a complex Rayleigh gain whose
//! Doppler spectrum is Gaussian with a 2-sigma width of `spread_hz` (the ITU-R F.1487 convention,
//! the same as `mfsk64_modem.py`). Gains are continuous over a whole session, so the fading seen
//! by successive frames of one exchange is correlated as it would be on air. White noise is set
//! by SNR in 2500 Hz for a unit-amplitude (power 0.5) signal.

use crate::fft::{Fft, C};
use crate::FS;

/// Deterministic random numbers (xorshift64*), no dependencies.
#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(splitmix(seed) | 1)
    }
    /// Uniform in (0, 1).
    pub fn uniform(&mut self) -> f64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        ((self.0.wrapping_mul(0x2545F4914F6CDD1D) >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    }
    /// Standard normal.
    pub fn normal(&mut self) -> f64 {
        (-2.0 * self.uniform().ln()).sqrt() * (2.0 * std::f64::consts::PI * self.uniform()).cos()
    }
}

fn splitmix(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9E3779B97F4A7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
    z ^ (z >> 31)
}

/// Standard normal value that depends only on (seed, index): the same sample of noise whatever
/// window of a recording asks for it.
pub fn normal_at(seed: u64, index: u64) -> f64 {
    let a = splitmix(seed ^ splitmix(index.wrapping_mul(2)));
    let b = splitmix(seed ^ splitmix(index.wrapping_mul(2) + 1));
    let u1 = ((a >> 11) as f64 + 0.5) / (1u64 << 53) as f64;
    let u2 = ((b >> 11) as f64 + 0.5) / (1u64 << 53) as f64;
    (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
}

/// Noise standard deviation per sample for a given SNR in 2500 Hz (signal power 0.5).
pub fn noise_sigma(snr_db: f64) -> f64 {
    (0.5 * FS as f64 / (2.0 * 2500.0 * 10f64.powf(snr_db / 10.0))).sqrt()
}

/// Add white noise for the given SNR in 2500 Hz.
pub fn add_noise(x: &mut [f64], snr_db: f64, rng: &mut Rng) {
    let s = noise_sigma(snr_db);
    x.iter_mut().for_each(|v| *v += s * rng.normal());
}

/// Complex Rayleigh gain with a Gaussian Doppler spectrum, unit mean power, sampled every `dt`.
#[derive(Clone, Debug)]
pub struct Doppler {
    g: Vec<C>,
    dt: f64,
}

impl Doppler {
    pub fn new(duration_s: f64, spread_hz: f64, rng: &mut Rng) -> Doppler {
        let dt = 0.01;
        let n = (duration_s / dt) as usize + 2;
        let m = (2 * n).next_power_of_two();
        let sig = spread_hz / 2.0;
        let fft = Fft::new(m);
        let w: Vec<C> = (0..m)
            .map(|_| C::new(rng.normal(), rng.normal()).scale(std::f64::consts::FRAC_1_SQRT_2))
            .collect();
        let mut wf = fft.forward(&w);
        for (k, v) in wf.iter_mut().enumerate() {
            let f = if k <= m / 2 {
                k as f64
            } else {
                k as f64 - m as f64
            } / (m as f64 * dt);
            *v = v.scale((-f * f / (4.0 * sig * sig)).exp());
        }
        let mut g = fft.inverse(&wf);
        g.truncate(n);
        let p = g.iter().map(|c| c.norm_sqr()).sum::<f64>() / n as f64;
        let s = 1.0 / p.max(1e-300).sqrt();
        g.iter_mut().for_each(|c| *c = c.scale(s));
        Doppler { g, dt }
    }

    /// Gain at time t seconds from the start (linear interpolation; held past the end).
    pub fn at(&self, t: f64) -> C {
        let x = (t / self.dt).max(0.0);
        let i = x as usize;
        if i + 1 >= self.g.len() {
            return *self.g.last().unwrap();
        }
        let f = x - i as f64;
        self.g[i].scale(1.0 - f) + self.g[i + 1].scale(f)
    }
}

/// A named channel: list of (delay ms, Doppler spread Hz) paths; empty = no fading.
pub fn preset(name: &str) -> Option<Vec<(f64, f64)>> {
    Some(match name {
        "awgn" => vec![],
        "good" => vec![(0.0, 0.1), (0.5, 0.1)],
        "moderate" => vec![(0.0, 0.5), (1.0, 0.5)],
        "poor" => vec![(0.0, 1.0), (2.0, 1.0)],
        "flat1" => vec![(0.0, 1.0)],
        "flat0.1" => vec![(0.0, 0.1)],
        _ => return None,
    })
}

pub const PRESETS: &[&str] = &["awgn", "good", "moderate", "poor", "flat1", "flat0.1"];

/// One direction of a link for a whole session: fading paths plus a fixed frequency offset.
#[derive(Clone, Debug)]
pub struct Link {
    paths: Vec<(usize, Doppler)>,
    pub freq_offset_hz: f64,
}

impl Link {
    pub fn new(paths: &[(f64, f64)], duration_s: f64, freq_offset_hz: f64, rng: &mut Rng) -> Link {
        Link {
            paths: paths
                .iter()
                .map(|&(d, s)| {
                    (
                        (d * 1e-3 * FS as f64).round() as usize,
                        Doppler::new(duration_s, s, rng),
                    )
                })
                .collect(),
            freq_offset_hz,
        }
    }

    pub fn awgn() -> Link {
        Link {
            paths: Vec::new(),
            freq_offset_hz: 0.0,
        }
    }

    /// Pass a transmission that starts `t0` seconds into the session through the link.
    pub fn apply(&self, x: &[f64], t0: f64) -> Vec<f64> {
        if self.paths.is_empty() && self.freq_offset_hz == 0.0 {
            return x.to_vec();
        }
        let z = analytic(x);
        let n = x.len();
        let np = (self.paths.len().max(1) as f64).sqrt();
        let w = 2.0 * std::f64::consts::PI * self.freq_offset_hz / FS as f64;
        (0..n)
            .map(|i| {
                let t = t0 + i as f64 / FS as f64;
                let y = if self.paths.is_empty() {
                    z[i]
                } else {
                    self.paths
                        .iter()
                        .filter(|(d, _)| i >= *d)
                        .map(|(d, g)| g.at(t) * z[i - d])
                        .fold(C::ZERO, |a, b| a + b)
                        .scale(1.0 / np)
                };
                (y * C::cis(w * i as f64)).re
            })
            .collect()
    }
}

/// Analytic signal x + j H{x} by FFT.
pub fn analytic(x: &[f64]) -> Vec<C> {
    let n = x.len();
    let fft = Fft::new(n);
    let mut f = fft.forward(&x.iter().map(|&v| C::new(v, 0.0)).collect::<Vec<_>>());
    for (k, v) in f.iter_mut().enumerate() {
        if k == 0 || (n % 2 == 0 && k == n / 2) {
            continue;
        }
        *v = if k < n.div_ceil(2) {
            v.scale(2.0)
        } else {
            C::ZERO
        };
    }
    fft.inverse(&f)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doppler_has_unit_power_and_right_coherence() {
        let mut r = Rng::new(3);
        let d = Doppler::new(4000.0, 0.5, &mut r);
        // correlation at lag tau is exp(-2 (pi sigma tau)^2) with sigma = 0.25 Hz
        let n = d.g.len();
        let corr = |lag: usize| {
            (0..n - lag)
                .map(|i| (d.g[i] * d.g[i + lag].conj()).re)
                .sum::<f64>()
                / (n - lag) as f64
        };
        assert!((corr(0) - 1.0).abs() < 1e-9);
        let tau: f64 = 1.0; // 100 samples of 10 ms
        let want = (-2.0 * (std::f64::consts::PI * 0.25 * tau).powi(2)).exp();
        assert!((corr(100) - want).abs() < 0.1, "{} vs {}", corr(100), want);
    }

    #[test]
    fn analytic_signal_and_link_power() {
        let x: Vec<f64> = (0..12000)
            .map(|i| (2.0 * std::f64::consts::PI * 1200.0 * i as f64 / 12000.0).sin())
            .collect();
        let z = analytic(&x);
        for i in 100..12000 - 100 {
            assert!((z[i].re - x[i]).abs() < 1e-9);
            assert!((z[i].norm_sqr() - 1.0).abs() < 1e-6);
        }
        let mut r = Rng::new(9);
        // averaged over many sessions, a fading link keeps the mean power
        let mut p = 0.0;
        for _ in 0..200 {
            let l = Link::new(&preset("moderate").unwrap(), 2.0, 0.0, &mut r);
            let y = l.apply(&x, 0.0);
            p += y.iter().map(|v| v * v).sum::<f64>() / y.len() as f64;
        }
        assert!((p / 200.0 - 0.5).abs() < 0.08, "{}", p / 200.0);
    }

    #[test]
    fn position_keyed_noise() {
        assert_eq!(normal_at(5, 1000), normal_at(5, 1000));
        let v: Vec<f64> = (0..20000).map(|i| normal_at(1, i)).collect();
        let m = v.iter().sum::<f64>() / v.len() as f64;
        let s = v.iter().map(|x| x * x).sum::<f64>() / v.len() as f64;
        assert!(m.abs() < 0.03 && (s - 1.0).abs() < 0.05);
    }
}
