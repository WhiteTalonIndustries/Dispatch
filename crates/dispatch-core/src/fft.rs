//! Mixed-radix complex FFT (factors 2, 3, 4, 5 and any other prime by direct DFT).

use std::ops::{Add, Mul, Sub};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct C {
    pub re: f64,
    pub im: f64,
}

impl C {
    pub const ZERO: C = C { re: 0.0, im: 0.0 };
    pub fn new(re: f64, im: f64) -> C {
        C { re, im }
    }
    /// exp(i * phase)
    pub fn cis(phase: f64) -> C {
        C {
            re: phase.cos(),
            im: phase.sin(),
        }
    }
    pub fn norm_sqr(self) -> f64 {
        self.re * self.re + self.im * self.im
    }
    pub fn conj(self) -> C {
        C {
            re: self.re,
            im: -self.im,
        }
    }
    pub fn scale(self, s: f64) -> C {
        C {
            re: self.re * s,
            im: self.im * s,
        }
    }
}
impl Add for C {
    type Output = C;
    fn add(self, o: C) -> C {
        C {
            re: self.re + o.re,
            im: self.im + o.im,
        }
    }
}
impl Sub for C {
    type Output = C;
    fn sub(self, o: C) -> C {
        C {
            re: self.re - o.re,
            im: self.im - o.im,
        }
    }
}
impl Mul for C {
    type Output = C;
    fn mul(self, o: C) -> C {
        C {
            re: self.re * o.re - self.im * o.im,
            im: self.re * o.im + self.im * o.re,
        }
    }
}

pub struct Fft {
    n: usize,
    factors: Vec<usize>,
    tw: Vec<C>, // exp(-2 pi i k / n)
}

impl Fft {
    pub fn new(n: usize) -> Fft {
        assert!(n > 0);
        let mut factors = Vec::new();
        let mut r = n;
        for p in [4usize, 2, 3, 5] {
            while r % p == 0 {
                factors.push(p);
                r /= p;
            }
        }
        let mut p = 7;
        while r > 1 {
            while r % p == 0 {
                factors.push(p);
                r /= p;
            }
            p += 2;
        }
        let tw = (0..n)
            .map(|k| C::cis(-2.0 * std::f64::consts::PI * k as f64 / n as f64))
            .collect();
        Fft { n, factors, tw }
    }

    pub fn len(&self) -> usize {
        self.n
    }

    pub fn is_empty(&self) -> bool {
        self.n == 0
    }

    /// Forward DFT: X[k] = sum x[j] exp(-2 pi i j k / n).
    pub fn forward(&self, x: &[C]) -> Vec<C> {
        assert_eq!(x.len(), self.n);
        let mut out = vec![C::ZERO; self.n];
        self.rec(x, 0, 1, &mut out, 0, 1);
        out
    }

    /// Inverse DFT including the 1/n factor.
    pub fn inverse(&self, x: &[C]) -> Vec<C> {
        let c: Vec<C> = x.iter().map(|v| v.conj()).collect();
        let s = 1.0 / self.n as f64;
        self.forward(&c)
            .into_iter()
            .map(|v| v.conj().scale(s))
            .collect()
    }

    fn rec(&self, x: &[C], off: usize, stride: usize, out: &mut [C], fi: usize, twstep: usize) {
        let n = out.len();
        if n == 1 {
            out[0] = x[off];
            return;
        }
        let p = self.factors[fi];
        let m = n / p;
        for q in 0..p {
            self.rec(
                x,
                off + q * stride,
                stride * p,
                &mut out[q * m..(q + 1) * m],
                fi + 1,
                twstep * p,
            );
        }
        let mut tmp = [C::ZERO; 8];
        let mut big = Vec::new();
        let t: &mut [C] = if p <= 8 {
            &mut tmp[..p]
        } else {
            big.resize(p, C::ZERO);
            &mut big[..]
        };
        if p == 2 {
            for k in 0..m {
                let a = out[k];
                let b = out[m + k] * self.tw[k * twstep];
                out[k] = a + b;
                out[m + k] = a - b;
            }
            return;
        }
        if p == 4 {
            for k in 0..m {
                let a0 = out[k];
                let a1 = out[m + k] * self.tw[k * twstep];
                let a2 = out[2 * m + k] * self.tw[2 * k * twstep];
                let a3 = out[3 * m + k] * self.tw[3 * k * twstep];
                let s02 = a0 + a2;
                let d02 = a0 - a2;
                let s13 = a1 + a3;
                let d13 = a1 - a3;
                let jd13 = C::new(d13.im, -d13.re); // -i * d13
                out[k] = s02 + s13;
                out[m + k] = d02 + jd13;
                out[2 * m + k] = s02 - s13;
                out[3 * m + k] = d02 - jd13;
            }
            return;
        }
        for k in 0..m {
            for q in 0..p {
                t[q] = out[q * m + k];
            }
            for r in 0..p {
                let idx = k + r * m;
                let mut s = C::ZERO;
                for (q, tq) in t.iter().enumerate() {
                    s = s + *tq * self.tw[(q * idx % n) * twstep];
                }
                out[idx] = s;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn naive(x: &[C]) -> Vec<C> {
        let n = x.len();
        (0..n)
            .map(|k| {
                x.iter().enumerate().fold(C::ZERO, |a, (j, v)| {
                    a + *v * C::cis(-2.0 * std::f64::consts::PI * (j * k % n) as f64 / n as f64)
                })
            })
            .collect()
    }
    #[test]
    fn matches_naive() {
        for n in [1usize, 2, 3, 4, 5, 6, 8, 12, 15, 30, 49, 96, 1536] {
            let x: Vec<C> = (0..n)
                .map(|i| C::new((i as f64 * 0.37).sin(), (i as f64 * 1.1).cos()))
                .collect();
            let a = Fft::new(n).forward(&x);
            let b = naive(&x);
            for (u, v) in a.iter().zip(&b) {
                assert!((*u - *v).norm_sqr().sqrt() < 1e-8 * n as f64, "n={}", n);
            }
            let back = Fft::new(n).inverse(&a);
            for (u, v) in back.iter().zip(&x) {
                assert!((*u - *v).norm_sqr().sqrt() < 1e-9 * n as f64);
            }
        }
    }
}
