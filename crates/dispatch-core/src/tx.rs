//! GFSK modulator (spec 3.2): continuous phase, Gaussian frequency smoothing BT = 4, 16 ms ramps.

use crate::special::erf;
use crate::{BT, DF, F0, FRAME_SYMS, FS, NSYM, RAMP};

/// Frequency pulse: one-symbol rectangle convolved with a Gaussian, 3 symbols long.
pub fn gfsk_pulse(bt: f64) -> Vec<f64> {
    let k = std::f64::consts::PI * (2.0 / std::f64::consts::LN_2).sqrt() * bt;
    (0..3 * NSYM)
        .map(|n| {
            let t = (n as f64 + 0.5 - 1.5 * NSYM as f64) / NSYM as f64;
            0.5 * (erf(k * (t + 0.5)) - erf(k * (t - 0.5)))
        })
        .collect()
}

/// Fractional tone index for every sample of a symbol sequence (first and last tones held).
pub fn tone_track(tones: &[u8], bt: f64) -> Vec<f64> {
    let n = tones.len();
    let g = gfsk_pulse(bt);
    let mut ext = Vec::with_capacity(n + 2);
    ext.push(tones[0] as f64);
    ext.extend(tones.iter().map(|&t| t as f64));
    ext.push(tones[n - 1] as f64);
    let mut out = vec![0.0; n * NSYM];
    for (s, o) in out.iter_mut().enumerate() {
        let c = s + 2 * NSYM; // index into the full convolution
        let ihi = c / NSYM;
        let ilo = ihi.saturating_sub(2);
        let mut acc = 0.0;
        for (i, e) in ext.iter().enumerate().take(ihi.min(n + 1) + 1).skip(ilo) {
            let j = c - i * NSYM;
            if j < 3 * NSYM {
                acc += e * g[j];
            }
        }
        *o = acc;
    }
    out
}

/// Audio for a sequence of tone indices on the 7.8125 Hz grid starting at `f0`.
/// Amplitude 1 (power 0.5), with raised-cosine ramps at both ends.
pub fn modulate_tones(tones: &[u8], f0: f64) -> Vec<f64> {
    let tr = tone_track(tones, BT);
    let mut phase = 0.0f64;
    let k = 2.0 * std::f64::consts::PI / FS as f64;
    let mut x: Vec<f64> = tr
        .iter()
        .map(|&t| {
            phase += f0 + t * DF;
            (k * phase).sin()
        })
        .collect();
    let n = x.len();
    for i in 0..RAMP {
        let w = 0.5 - 0.5 * (std::f64::consts::PI * i as f64 / RAMP as f64).cos();
        x[i] *= w;
        x[n - 1 - i] *= w;
    }
    x
}

/// One DATA frame (27.648 s) from its 192 data tones.
pub fn modulate(data_tones: &[u8]) -> Vec<f64> {
    let t = crate::frame::frame_tones(data_tones);
    assert_eq!(t.len(), FRAME_SYMS);
    modulate_tones(&t, F0)
}
