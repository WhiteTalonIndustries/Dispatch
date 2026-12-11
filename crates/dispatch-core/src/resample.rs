//! Exact 4:1 rate conversion between 48 kHz sound cards and the 12 kHz modem (spec 9.7).
//! Windowed-sinc low-pass, cut-off 5 kHz, 255 taps, Blackman window, unity gain at DC.

const TAPS: usize = 255;

fn lowpass() -> Vec<f64> {
    let fc = 5000.0 / 48000.0;
    let h: Vec<f64> = (0..TAPS)
        .map(|n| {
            let m = n as f64 - (TAPS - 1) as f64 / 2.0;
            let s = if m == 0.0 {
                2.0 * fc
            } else {
                (2.0 * std::f64::consts::PI * fc * m).sin() / (std::f64::consts::PI * m)
            };
            let a = 2.0 * std::f64::consts::PI * n as f64 / (TAPS - 1) as f64;
            s * (0.42 - 0.5 * a.cos() + 0.08 * (2.0 * a).cos())
        })
        .collect();
    let g: f64 = h.iter().sum();
    h.into_iter().map(|v| v / g).collect()
}

/// 48 kHz -> 12 kHz (output sample k is centred on input sample 4k). Samples outside `x` are 0,
/// so callers that cut windows out of a stream should include about 128 input samples of margin.
pub fn decimate4(x: &[f64]) -> Vec<f64> {
    let h = lowpass();
    let half = (TAPS as isize - 1) / 2;
    (0..x.len() / 4)
        .map(|k| {
            let c = 4 * k as isize;
            h.iter()
                .enumerate()
                .map(|(n, hn)| {
                    let i = c + n as isize - half;
                    if i >= 0 && (i as usize) < x.len() {
                        hn * x[i as usize]
                    } else {
                        0.0
                    }
                })
                .sum::<f64>()
        })
        .collect()
}

/// 12 kHz -> 48 kHz (output sample 4k is input sample k): zero-stuff and low-pass, gain 4.
pub fn interpolate4(x: &[f64]) -> Vec<f64> {
    let h = lowpass();
    let half = (TAPS as isize - 1) / 2;
    let n = 4 * x.len();
    (0..n as isize)
        .map(|j| {
            // sum over input samples k with 4k within the filter span around j
            let lo = (j - half).max(0);
            let hi = (j + half).min(n as isize - 1);
            let mut s = 0.0;
            let mut t = (lo + 3) / 4 * 4;
            while t <= hi {
                s += h[(t - j + half) as usize] * x[(t / 4) as usize];
                t += 4;
            }
            4.0 * s
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_of_an_in_band_tone() {
        let x: Vec<f64> = (0..12000)
            .map(|i| (2.0 * std::f64::consts::PI * 1234.5 * i as f64 / 12000.0).sin())
            .collect();
        let up = interpolate4(&x);
        // the 48 kHz signal is the same tone
        for j in 2000..46000 {
            let want = (2.0 * std::f64::consts::PI * 1234.5 * j as f64 / 48000.0).sin();
            assert!((up[j] - want).abs() < 2e-3, "{j}: {} vs {want}", up[j]);
        }
        let back = decimate4(&up);
        for k in 500..11500 {
            assert!((back[k] - x[k]).abs() < 2e-3);
        }
        // a 9 kHz tone at 48 kHz is removed by decimation (it would alias to 3 kHz)
        let y: Vec<f64> = (0..48000)
            .map(|i| (2.0 * std::f64::consts::PI * 9000.0 * i as f64 / 48000.0).sin())
            .collect();
        let d = decimate4(&y);
        let p = d[500..11500].iter().map(|v| v * v).sum::<f64>() / 11000.0;
        assert!(p < 1e-7, "{p}");
    }
}
