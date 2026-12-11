//! Special functions (no libm dependency).

/// Complementary error function, Chebyshev fit (fractional error < 1.2e-7).
pub fn erfc(x: f64) -> f64 {
    let z = x.abs();
    let t = 1.0 / (1.0 + 0.5 * z);
    let ans = t
        * (-z * z - 1.26551223
            + t * (1.00002368
                + t * (0.37409196
                    + t * (0.09678418
                        + t * (-0.18628806
                            + t * (0.27886807
                                + t * (-1.13520398
                                    + t * (1.48851587 + t * (-0.82215223 + t * 0.17087277)))))))))
            .exp();
    if x >= 0.0 {
        ans
    } else {
        2.0 - ans
    }
}

pub fn erf(x: f64) -> f64 {
    1.0 - erfc(x)
}

/// Exponentially scaled modified Bessel function I0(x) * exp(-|x|) (relative error ~1e-7).
pub fn i0e(x: f64) -> f64 {
    let ax = x.abs();
    if ax < 3.75 {
        let y = (x / 3.75) * (x / 3.75);
        (1.0 + y
            * (3.5156229
                + y * (3.0899424
                    + y * (1.2067492 + y * (0.2659732 + y * (0.0360768 + y * 0.0045813))))))
            * (-ax).exp()
    } else {
        let y = 3.75 / ax;
        (0.39894228
            + y * (0.01328592
                + y * (0.00225319
                    + y * (-0.00157565
                        + y * (0.00916281
                            + y * (-0.02057706
                                + y * (0.02635537 + y * (-0.01647633 + y * 0.00392377))))))))
            / ax.sqrt()
    }
}

/// ln I0(x) for x >= 0, without overflow.
pub fn ln_i0(x: f64) -> f64 {
    i0e(x).ln() + x
}

/// ln(sum exp(v)).
pub fn logsumexp(v: &[f64]) -> f64 {
    let m = v.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    if !m.is_finite() {
        return m;
    }
    m + v.iter().map(|x| (x - m).exp()).sum::<f64>().ln()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn values() {
        assert!((erf(0.5) - 0.5204998778).abs() < 2e-7);
        assert!((erf(-1.3) + 0.9340079449).abs() < 2e-7);
        assert!((i0e(1.0) - 0.4657596076).abs() < 1e-6);
        assert!((i0e(10.0) - 0.1278333372).abs() < 1e-6);
        assert!((ln_i0(50.0) - (50.0 + (0.05656163f64).ln())).abs() < 1e-4);
    }
}
