//! Small numeric helpers matching the reference (NumPy/SciPy) behaviour.

/// Median, averaging the two middle values for even lengths (as `numpy.median`).
pub fn median(v: &[f64]) -> f64 {
    let n = v.len();
    assert!(n > 0);
    let mut w: Vec<f64> = v.to_vec();
    let (_, m, _) = w.select_nth_unstable_by(n / 2, |a, b| {
        a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal)
    });
    let hi = *m;
    if n % 2 == 1 {
        hi
    } else {
        let lo = w[..n / 2].iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        0.5 * (lo + hi)
    }
}

/// Running median with an odd window and edge replication (`scipy.ndimage.median_filter`,
/// mode "nearest"). Uses a sorted window, O(n * w).
pub fn median_filter(v: &[f64], size: usize) -> Vec<f64> {
    assert!(size % 2 == 1);
    let n = v.len();
    let h = size / 2;
    let at = |i: isize| -> f64 { v[i.clamp(0, n as isize - 1) as usize] };
    let mut win: Vec<f64> = (-(h as isize)..=h as isize).map(at).collect();
    win.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        out.push(win[h]);
        if i + 1 < n {
            let old = at(i as isize - h as isize);
            let new = at(i as isize + h as isize + 1);
            let p = win.partition_point(|x| *x < old);
            win.remove(p);
            let q = win.partition_point(|x| *x < new);
            win.insert(q, new);
        }
    }
    out
}

/// Grow a boolean mask by `guard` samples on each side (convolution with ones, "same").
pub fn dilate(mask: &[bool], guard: usize) -> Vec<bool> {
    let n = mask.len();
    let mut pre = vec![0usize; n + 1];
    for i in 0..n {
        pre[i + 1] = pre[i] + mask[i] as usize;
    }
    (0..n)
        .map(|j| pre[(j + guard + 1).min(n)] > pre[j.saturating_sub(guard)])
        .collect()
}

/// Bits (0/1) to bytes, MSB first; the last byte is zero-padded.
pub fn bits_to_bytes(bits: &[u8]) -> Vec<u8> {
    bits.chunks(8)
        .map(|c| {
            c.iter()
                .enumerate()
                .fold(0u8, |a, (i, b)| a | (b << (7 - i)))
        })
        .collect()
}

pub fn bytes_to_bits(bytes: &[u8], nbits: usize) -> Vec<u8> {
    (0..nbits)
        .map(|i| (bytes[i / 8] >> (7 - i % 8)) & 1)
        .collect()
}

pub fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

pub fn from_hex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

/// Unsigned integer from bits, MSB first.
pub fn int_of(bits: &[u8]) -> u64 {
    bits.iter().fold(0u64, |a, &b| (a << 1) | b as u64)
}

pub fn bits_of(v: u64, n: usize) -> Vec<u8> {
    (0..n).map(|i| ((v >> (n - 1 - i)) & 1) as u8).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn medians() {
        assert_eq!(median(&[3.0, 1.0, 2.0]), 2.0);
        assert_eq!(median(&[4.0, 1.0, 2.0, 3.0]), 2.5);
        assert_eq!(
            median_filter(&[1.0, 9.0, 2.0, 8.0, 3.0], 3),
            vec![1.0, 2.0, 8.0, 3.0, 3.0]
        );
        assert_eq!(
            dilate(&[false, false, true, false, false, false], 1),
            vec![false, true, true, true, false, false]
        );
    }
}
