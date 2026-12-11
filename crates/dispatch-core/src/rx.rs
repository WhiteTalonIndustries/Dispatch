//! Reference receiver (spec 3.5-3.7, 4.3): carrier removal, noise blanker, coarse Costas search,
//! refinement, drift tracking, and three-pass decoding (plain, gain-normalised, interference erasure).

use crate::crc;
use crate::fft::{Fft, C};
use crate::ldpc::Ldpc;
use crate::special::{ln_i0, logsumexp};
use crate::util::{dilate, median, median_filter};
use crate::{
    data_pos, sync_pos, sync_tones, BIN0, BPS, FRAME_SAMPLES, FRAME_SYMS, FS, HOP, M, NSYM,
    SYNC_BLOCK_START,
};

const SYNC_CAP: f64 = 30.0;
const COARSE_DELTAS: [f64; 5] = [-5.0, -2.5, 0.0, 2.5, 5.0];
const MAX_START_S: f64 = 2.0;
const N_CAND: usize = 3;
const OCC_WIN: usize = 17;
const OCC_LVL: f64 = 4.0;
const OCC_THR: f64 = 0.2;
const PEAK_THR: f64 = 4.0;
const LDPC_ITERS: usize = 80;

/// What the receiver saw of a DATA frame in one slot of an established link.
#[derive(Clone, Debug)]
pub struct Observation {
    pub llr: Vec<f64>, // 1152 soft values in codeword order, positive = bit 0
    pub sync_metric: f64,
    pub snr_db: f64,
    pub start: usize,
    pub decoded: Option<Vec<u8>>, // 560-bit payload when the frame decoded on its own
}

/// A frame recovered by the receiver.
#[derive(Clone, Debug)]
pub struct Decoded {
    pub payload: Vec<u8>, // 560 bits
    pub start: usize,     // sample index of the frame start
    pub freq_offset: f64, // Hz, at the frame centre
    pub snr_db: f64,      // estimated SNR in 2500 Hz
}

/// Where a frame's sync symbols sit, for the searches shared by DATA and short frames.
pub(crate) struct Layout {
    pub bin0: usize,    // FFT bin of the frame's lowest tone
    pub ncols: usize,   // tones in the frame's grid
    pub samples: usize, // frame length
    pub sync_pos: Vec<usize>,
    pub sync_tones: Vec<usize>,
    pub max_start_s: f64,
}

/// `n` FFT bins from `bin0` of the window x[start..start+NSYM] mixed by `mix`.
pub(crate) fn bins_at(
    fft: &Fft,
    x: &[f64],
    start: usize,
    mix: &[C],
    bin0: usize,
    n: usize,
) -> Vec<C> {
    let buf: Vec<C> = mix
        .iter()
        .zip(&x[start..start + NSYM])
        .map(|(m, &v)| m.scale(v))
        .collect();
    fft.forward(&buf)[bin0..bin0 + n].to_vec()
}

/// Coarse search (spec 4.3): up to N_CAND (start, frequency offset) candidates.
pub(crate) fn coarse_search(fft: &Fft, lay: &Layout, x: &[f64]) -> Vec<(usize, f64)> {
    let nc = lay.ncols;
    let last = *lay.sync_pos.last().unwrap();
    if x.len() < lay.samples {
        return Vec::new();
    }
    let nwin = (x.len() - NSYM) / HOP + 1;
    let jmax = ((lay.max_start_s * FS as f64 / HOP as f64) as usize).min(nwin - 1 - 8 * last);
    let mut best_m = vec![f64::NEG_INFINITY; jmax + 1];
    let mut best_d = vec![0.0; jmax + 1];
    for &d in COARSE_DELTAS.iter() {
        // spectrogram of x mixed down by d (absolute time reference)
        let w = -2.0 * std::f64::consts::PI * d / FS as f64;
        let xm: Vec<C> = x
            .iter()
            .enumerate()
            .map(|(i, &v)| C::cis(w * i as f64).scale(v))
            .collect();
        let mut p = vec![0.0f64; nwin * nc];
        for j in 0..nwin {
            let s0 = j * HOP;
            let f = fft.forward(&xm[s0..s0 + NSYM]);
            for k in 0..nc {
                p[j * nc + k] = f[lay.bin0 + k].norm_sqr();
            }
        }
        let pmax = p.iter().cloned().fold(0.0, f64::max);
        for j in 0..nwin {
            let row = &mut p[j * nc..(j + 1) * nc];
            let d = median(row).max(1e-12 * pmax + 1e-300);
            row.iter_mut().for_each(|v| *v /= d);
        }
        let pmax = p.iter().cloned().fold(0.0, f64::max);
        let pall = median(&p);
        for k in 0..nc {
            let col: Vec<f64> = (0..nwin).map(|j| p[j * nc + k]).collect();
            let d = median(&col).max(pall).max(1e-12 * pmax + 1e-300);
            for j in 0..nwin {
                p[j * nc + k] /= d;
            }
        }
        p.iter_mut().for_each(|v| *v = compress(*v));
        for j in 0..=jmax {
            let m: f64 = lay
                .sync_pos
                .iter()
                .zip(&lay.sync_tones)
                .map(|(&s, &t)| p[(j + 8 * s) * nc + t])
                .sum();
            if m > best_m[j] {
                best_m[j] = m;
                best_d[j] = d;
            }
        }
    }
    let mut order: Vec<usize> = (0..=jmax).collect();
    order.sort_by(|&a, &b| {
        best_m[b]
            .partial_cmp(&best_m[a])
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut out: Vec<(usize, f64)> = Vec::new();
    for j in order {
        if out
            .iter()
            .all(|&(c, _)| (j as isize - c as isize).abs() >= 8)
        {
            out.push((j, best_d[j]));
            if out.len() == N_CAND {
                break;
            }
        }
    }
    out.into_iter().map(|(j, d)| (j * HOP, d)).collect()
}

/// Capped sync metric over the given symbols and tones.
pub(crate) fn sync_metric_at(
    fft: &Fft,
    lay: &Layout,
    x: &[f64],
    tau: usize,
    d: f64,
    syms: &[usize],
    tones: &[usize],
) -> f64 {
    let nc = lay.ncols;
    let mix = Receiver::mix_table(d);
    let mut p = Vec::with_capacity(syms.len() * nc);
    for &s in syms {
        p.extend(
            bins_at(fft, x, tau + NSYM * s, &mix, lay.bin0, nc)
                .iter()
                .map(|c| c.norm_sqr()),
        );
    }
    capped(&mut p);
    (0..syms.len()).map(|i| p[i * nc + tones[i]]).sum()
}

/// Refinement: +-192 samples in steps of 32, +-1.25 Hz in steps of 0.625 Hz.
pub(crate) fn refine_at(fft: &Fft, lay: &Layout, x: &[f64], tau0: usize, d0: f64) -> (usize, f64) {
    let mut best = (-1.0, tau0, d0);
    for di in -2..=2 {
        let dd = d0 + di as f64 * 0.625;
        for ti in (-192isize..=192).step_by(32) {
            let tt = tau0 as isize + ti;
            if tt < 0 || tt as usize + lay.samples > x.len() {
                continue;
            }
            let m = sync_metric_at(fft, lay, x, tt as usize, dd, &lay.sync_pos, &lay.sync_tones);
            if m > best.0 {
                best = (m, tt as usize, dd);
            }
        }
    }
    (best.1, best.2)
}

pub struct Receiver {
    lay: Layout,
    fft: Fft,
    code: Ldpc,
    sync_pos: [usize; 24],
    sync_tones: [usize; 24],
    data_pos: Vec<usize>,
}

impl Default for Receiver {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) fn compress(p: f64) -> f64 {
    if p > SYNC_CAP {
        SYNC_CAP * (1.0 + (p / SYNC_CAP).ln())
    } else {
        p
    }
}

/// Normalise by the median (or a tiny fraction of the max) and soft-limit.
pub(crate) fn capped(p: &mut [f64]) {
    let mx = p.iter().cloned().fold(0.0, f64::max);
    let d = median(p).max(1e-12 * mx + 1e-300);
    for v in p.iter_mut() {
        *v = compress(*v / d);
    }
}

impl Receiver {
    pub fn new() -> Receiver {
        Receiver {
            lay: Layout {
                bin0: BIN0,
                ncols: M,
                samples: FRAME_SAMPLES,
                sync_pos: sync_pos().to_vec(),
                sync_tones: sync_tones().to_vec(),
                max_start_s: MAX_START_S,
            },
            fft: Fft::new(NSYM),
            code: Ldpc::data(),
            sync_pos: sync_pos(),
            sync_tones: sync_tones(),
            data_pos: data_pos(),
        }
    }

    /// Mixing table exp(-2 pi i df n / FS), n = 0..NSYM.
    pub(crate) fn mix_table(df: f64) -> Vec<C> {
        let w = -2.0 * std::f64::consts::PI * df / FS as f64;
        (0..NSYM).map(|n| C::cis(w * n as f64)).collect()
    }

    /// 64 tone-bin values of one symbol window x[start..start+NSYM], mixed down by a table from
    /// `mix_table` (phase referenced to the window start).
    fn bins(&self, x: &[f64], start: usize, mix: &[C]) -> [C; M] {
        let mut out = [C::ZERO; M];
        out.copy_from_slice(&bins_at(&self.fft, x, start, mix, BIN0, M));
        out
    }

    /// Full receive of one slot of audio (12 kHz): returns every CRC-valid frame found.
    pub fn receive(&self, y: &[f64]) -> Vec<Decoded> {
        let y = front_end(y);
        let mut out: Vec<Decoded> = Vec::new();
        for (tau, d) in self.coarse_candidates(&y) {
            let (tau, d) = self.refine(&y, tau, d);
            if let Some(dec) = self.decode_at(&y, tau, d) {
                if !out.iter().any(|o| o.payload == dec.payload) {
                    out.push(dec);
                }
            }
        }
        out
    }

    pub fn coarse_candidates(&self, x: &[f64]) -> Vec<(usize, f64)> {
        coarse_search(&self.fft, &self.lay, x)
    }

    fn sync_metric(&self, x: &[f64], tau: usize, d: f64, syms: &[usize], tones: &[usize]) -> f64 {
        sync_metric_at(&self.fft, &self.lay, x, tau, d, syms, tones)
    }

    pub fn refine(&self, x: &[f64], tau0: usize, d0: f64) -> (usize, f64) {
        refine_at(&self.fft, &self.lay, x, tau0, d0)
    }

    /// Per-symbol frequency offset from the three sync blocks (spec 4.3).
    pub fn track(&self, x: &[f64], tau: usize, d: f64) -> Vec<f64> {
        let centres = [3.5, 107.5, 211.5];
        let mut est = [0.0; 3];
        for (b, &s0) in SYNC_BLOCK_START.iter().enumerate() {
            let syms: Vec<usize> = (s0..s0 + 8).collect();
            let tones = &self.sync_tones[8 * b..8 * b + 8];
            let mut bestm = f64::NEG_INFINITY;
            let mut bestd = d;
            for g in -32..=32 {
                let dd = d + g as f64 * 0.25;
                let m = self.sync_metric(x, tau, dd, &syms, tones);
                if m > bestm {
                    bestm = m;
                    bestd = dd;
                }
            }
            est[b] = bestd;
        }
        let mc = centres.iter().sum::<f64>() / 3.0;
        let me = est.iter().sum::<f64>() / 3.0;
        let slope = (0..3)
            .map(|i| (centres[i] - mc) * (est[i] - me))
            .sum::<f64>()
            / (0..3).map(|i| (centres[i] - mc).powi(2)).sum::<f64>();
        let icpt = me - slope * mc;
        if slope.abs() * FRAME_SYMS as f64 >= 0.5 {
            (0..FRAME_SYMS).map(|k| icpt + slope * k as f64).collect()
        } else {
            vec![me; FRAME_SYMS]
        }
    }

    pub fn decode_at(&self, x: &[f64], tau: usize, d: f64) -> Option<Decoded> {
        if tau + FRAME_SAMPLES > x.len() {
            return None;
        }
        let dk = self.track(x, tau, d);
        let b: Vec<[C; M]> = (0..FRAME_SYMS)
            .map(|k| self.bins(x, tau + NSYM * k, &Self::mix_table(dk[k])))
            .collect();
        let p: Vec<Vec<f64>> = b
            .iter()
            .map(|r| r.iter().map(|c| c.norm_sqr()).collect())
            .collect();
        let found = self.decode_plain(&p).or_else(|| {
            let g = gain_normalise(&p);
            self.decode_plain(&g).or_else(|| self.decode_erase(&g))
        })?;
        Some(Decoded {
            payload: found.0,
            start: tau,
            freq_offset: dk[FRAME_SYMS / 2],
            snr_db: found.1,
        })
    }

    fn llr_decode(&self, ln_i0: &[Vec<f64>]) -> Option<Vec<u8>> {
        self.decode_llr(&self.llr_of(ln_i0))
    }

    /// Decode soft values in codeword order, for example the sum of several received copies of
    /// one part (spec 8.5). Returns the 560-bit payload if the CRC checks.
    pub fn decode_llr(&self, llr: &[f64]) -> Option<Vec<u8>> {
        let (dec, _) = self.code.decode(llr, LDPC_ITERS);
        if crc::crc_ok(&dec) {
            Some(dec[..dec.len() - 16].to_vec())
        } else {
            None
        }
    }

    /// Per-tone ln I0 metrics of the 192 data symbols -> clipped LLRs in codeword order.
    fn llr_of(&self, ln_i0: &[Vec<f64>]) -> Vec<f64> {
        let mut llr = Vec::with_capacity(192 * BPS);
        let mut z = Vec::with_capacity(32);
        let mut o = Vec::with_capacity(32);
        for row in ln_i0 {
            for k in 0..BPS {
                z.clear();
                o.clear();
                for (t, &v) in row.iter().enumerate() {
                    if (t >> (BPS - 1 - k)) & 1 == 0 {
                        z.push(v)
                    } else {
                        o.push(v)
                    }
                }
                llr.push((logsumexp(&z) - logsumexp(&o)).clamp(-50.0, 50.0));
            }
        }
        self.code.deinterleave(&llr)
    }

    /// One slot of an established link (spec 8.5). Returns the frame if it decodes on its own;
    /// otherwise the soft values of the strongest candidate whose sync metric (mean sync-tone
    /// power over the noise level; about 1.6 for noise alone) is at least 3, so they can be added
    /// to other copies of the same part. None when no DATA frame is detected.
    pub fn observe(&self, y: &[f64]) -> Option<Observation> {
        let y = front_end(y);
        let mut best: Option<Observation> = None;
        for (tau, d) in self.coarse_candidates(&y) {
            let (tau, d) = self.refine(&y, tau, d);
            if tau + FRAME_SAMPLES > y.len() {
                continue;
            }
            let dk = self.track(&y, tau, d);
            let p: Vec<Vec<f64>> = (0..FRAME_SYMS)
                .map(|k| {
                    self.bins(&y, tau + NSYM * k, &Self::mix_table(dk[k]))
                        .iter()
                        .map(|c| c.norm_sqr())
                        .collect()
                })
                .collect();
            let pd: Vec<f64> = self
                .data_pos
                .iter()
                .flat_map(|&r| p[r].iter().cloned())
                .collect();
            let n0 = median(&pd) / std::f64::consts::LN_2;
            let sm: f64 = (0..24)
                .map(|i| p[self.sync_pos[i]][self.sync_tones[i]])
                .sum::<f64>()
                / 24.0
                / n0;
            let es = (sm - 1.0).max(0.3);
            let a = 2.0 * es.sqrt();
            let li: Vec<Vec<f64>> = self
                .data_pos
                .iter()
                .map(|&r| p[r].iter().map(|&v| ln_i0(a * (v / n0).sqrt())).collect())
                .collect();
            let llr = self.llr_of(&li);
            let decoded = self.decode_llr(&llr).or_else(|| {
                let g = gain_normalise(&p);
                self.decode_plain(&g)
                    .or_else(|| self.decode_erase(&g))
                    .map(|f| f.0)
            });
            let obs = Observation {
                llr,
                sync_metric: sm,
                snr_db: Self::es_to_snr(es),
                start: tau,
                decoded,
            };
            if obs.decoded.is_some() {
                return Some(obs);
            }
            if sm >= 3.0 && best.as_ref().map(|b| sm > b.sync_metric).unwrap_or(true) {
                best = Some(obs);
            }
        }
        best
    }

    pub(crate) fn es_to_snr(es: f64) -> f64 {
        10.0 * es.max(1e-9).log10() - 25.05
    }

    /// Pass 1 (and 2 on gain-normalised input): plain soft metric.
    fn decode_plain(&self, p: &[Vec<f64>]) -> Option<(Vec<u8>, f64)> {
        let pd: Vec<f64> = self
            .data_pos
            .iter()
            .flat_map(|&r| p[r].iter().cloned())
            .collect();
        let n0 = median(&pd) / std::f64::consts::LN_2;
        let sm: f64 = (0..24)
            .map(|i| p[self.sync_pos[i]][self.sync_tones[i]])
            .sum::<f64>()
            / 24.0;
        let es = (sm / n0 - 1.0).max(0.3);
        let a = 2.0 * es.sqrt();
        let li: Vec<Vec<f64>> = self
            .data_pos
            .iter()
            .map(|&r| p[r].iter().map(|&v| ln_i0(a * (v / n0).sqrt())).collect())
            .collect();
        self.llr_decode(&li).map(|pl| (pl, Self::es_to_snr(es)))
    }

    /// Pass 3: occupancy erasure of interference-hit cells (spec 3.6).
    fn decode_erase(&self, p: &[Vec<f64>]) -> Option<(Vec<u8>, f64)> {
        let nr = FRAME_SYMS;
        let is_data: Vec<bool> = {
            let mut v = vec![true; nr];
            for &s in &self.sync_pos {
                v[s] = false;
            }
            v
        };
        let pd: Vec<f64> = self
            .data_pos
            .iter()
            .flat_map(|&r| p[r].iter().cloned())
            .collect();
        let mut n0 = median(&pd) / std::f64::consts::LN_2;
        let mut busy = vec![vec![false; M]; nr];
        for _ in 0..2 {
            let hot: Vec<Vec<f64>> = p
                .iter()
                .map(|r| r.iter().map(|&v| (v / n0 > OCC_LVL) as u8 as f64).collect())
                .collect();
            let h = OCC_WIN / 2;
            let mut b0 = vec![vec![false; M]; nr];
            for (r, br) in b0.iter_mut().enumerate() {
                for (c, bc) in br.iter_mut().enumerate() {
                    let s: f64 = (0..OCC_WIN)
                        .map(|i| {
                            hot[(r as isize + i as isize - h as isize).clamp(0, nr as isize - 1)
                                as usize][c]
                        })
                        .sum();
                    *bc = s / OCC_WIN as f64 >= OCC_THR;
                }
            }
            for r in 0..nr {
                for c in 0..M {
                    busy[r][c] = (r.saturating_sub(1)..=(r + 1).min(nr - 1))
                        .any(|rr| (c.saturating_sub(1)..=(c + 1).min(M - 1)).any(|cc| b0[rr][cc]));
                }
            }
            let mut quiet: Vec<f64> = Vec::new();
            for r in (0..nr).filter(|&r| is_data[r]) {
                for c in 0..M {
                    if !busy[r][c] {
                        quiet.push(p[r][c]);
                    }
                }
            }
            if quiet.len() as f64 > 0.3 * (192 * M) as f64 {
                n0 = median(&quiet) / std::f64::consts::LN_2;
            }
        }
        let sv: Vec<f64> = (0..24)
            .filter(|&i| !busy[self.sync_pos[i]][self.sync_tones[i]])
            .map(|i| p[self.sync_pos[i]][self.sync_tones[i]] / n0)
            .collect();
        let sv = if sv.len() >= 6 {
            sv
        } else {
            (0..24)
                .map(|i| p[self.sync_pos[i]][self.sync_tones[i]] / n0)
                .collect()
        };
        let es = (median(&sv) - 1.0).max(0.3);
        let a = 2.0 * es.sqrt();
        let li: Vec<Vec<f64>> = self
            .data_pos
            .iter()
            .map(|&r| {
                (0..M)
                    .map(|c| {
                        let v = p[r][c] / n0;
                        if busy[r][c] || v > PEAK_THR * (es + 1.0) {
                            es
                        } else {
                            ln_i0(a * v.sqrt())
                        }
                    })
                    .collect()
            })
            .collect();
        self.llr_decode(&li).map(|pl| (pl, Self::es_to_snr(es)))
    }
}

/// Per-symbol gain normalisation (spec 3.7), on bin powers.
pub fn gain_normalise(p: &[Vec<f64>]) -> Vec<Vec<f64>> {
    let nr = p.len();
    let mut g: Vec<f64> = (0..nr)
        .map(|r| {
            let row: Vec<f64> = (0..p[r].len())
                .map(|c| {
                    let mut w = [
                        p[r.saturating_sub(1)][c],
                        p[r][c],
                        p[(r + 1).min(nr - 1)][c],
                    ];
                    w.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                    w[1]
                })
                .collect();
            median(&row)
        })
        .collect();
    let gm = median(&g);
    g.iter_mut().for_each(|v| *v = (*v / gm).max(1e-12));
    p.iter()
        .zip(&g)
        .map(|(r, &gv)| r.iter().map(|&v| v / gv).collect())
        .collect()
}

/// Remove steady narrowband lines with one FFT over the whole buffer (spec 3.5).
pub fn remove_lines(y: &[f64]) -> Vec<f64> {
    let n = y.len();
    let fft = Fft::new(n);
    let mut yf = fft.forward(&y.iter().map(|&v| C::new(v, 0.0)).collect::<Vec<_>>());
    let half = n / 2 + 1;
    let p: Vec<f64> = yf[..half].iter().map(|c| c.norm_sqr()).collect();
    let med = median_filter(&p, 1001);
    let thr = 10f64.powf(1.3);
    let hit: Vec<bool> = p.iter().zip(&med).map(|(a, m)| *a > m * thr).collect();
    if !hit.iter().any(|&h| h) {
        return y.to_vec();
    }
    let hit = dilate(&hit, 3);
    for k in 0..half {
        if hit[k] {
            yf[k] = C::ZERO;
            if k > 0 && k < n - k {
                yf[n - k] = C::ZERO;
            }
        }
    }
    fft.inverse(&yf).iter().map(|c| c.re).collect()
}

/// Noise blanker with a local robust level (spec 3.5).
pub fn blank(y: &[f64]) -> Vec<f64> {
    const BLK: usize = 72;
    let n = y.len() / BLK * BLK;
    if n == 0 {
        return y.to_vec();
    }
    let m: Vec<f64> = y[..n]
        .chunks(BLK)
        .map(|c| median(&c.iter().map(|v| v.abs()).collect::<Vec<_>>()))
        .collect();
    let m = median_filter(&m, 7);
    let level = |i: usize| m[(i / BLK).min(m.len() - 1)] / 0.6745;
    let bad: Vec<bool> = y
        .iter()
        .enumerate()
        .map(|(i, v)| v.abs() > 4.0 * level(i))
        .collect();
    if !bad.iter().any(|&b| b) {
        return y.to_vec();
    }
    let bad = dilate(&bad, 24);
    y.iter()
        .zip(&bad)
        .map(|(&v, &b)| if b { 0.0 } else { v })
        .collect()
}

/// Receiver front end: carrier removal, then the noise blanker.
pub fn front_end(y: &[f64]) -> Vec<f64> {
    blank(&remove_lines(y))
}
