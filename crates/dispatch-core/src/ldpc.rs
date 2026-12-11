//! Systematic IRA LDPC codes from the frozen annex tables (Annex A, B and F), with a sum-product
//! (tanh) decoder and the bit interleaver.

pub struct Ldpc {
    pub k: usize,
    pub m: usize,
    pub n: usize,
    rows: Vec<Vec<usize>>, // info columns of each check row
    ev: Vec<usize>,        // edge -> variable
    ec: Vec<usize>,        // edge -> check
    pub perm: Vec<usize>,  // transmitted bit j = coded bit perm[j]
    pub inv: Vec<usize>,   // coded bit i is transmitted bit inv[i]
}

fn parse_rows(text: &str, m: usize) -> Vec<Vec<usize>> {
    let mut rows = vec![Vec::new(); m];
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (r, cols) = line.split_once(':').expect("row line");
        let r: usize = r.trim().parse().unwrap();
        rows[r] = cols
            .split_whitespace()
            .map(|c| c.parse().unwrap())
            .collect();
    }
    rows
}

fn parse_perm(text: &str) -> Vec<usize> {
    text.lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .flat_map(|l| {
            l.split_whitespace()
                .map(|v| v.parse::<usize>().unwrap())
                .collect::<Vec<_>>()
        })
        .collect()
}

impl Ldpc {
    pub fn from_tables(k: usize, n: usize, rows_txt: &str, perm_txt: &str) -> Ldpc {
        let m = n - k;
        let rows = parse_rows(rows_txt, m);
        let perm = parse_perm(perm_txt);
        assert_eq!(perm.len(), n);
        let mut inv = vec![0; n];
        for (j, &p) in perm.iter().enumerate() {
            inv[p] = j;
        }
        let (mut ev, mut ec) = (Vec::new(), Vec::new());
        for (r, cols) in rows.iter().enumerate() {
            for &c in cols {
                ev.push(c);
                ec.push(r);
            }
        }
        for r in 0..m {
            ev.push(k + r);
            ec.push(r);
            if r > 0 {
                ev.push(k + r - 1);
                ec.push(r);
            }
        }
        Ldpc {
            k,
            m,
            n,
            rows,
            ev,
            ec,
            perm,
            inv,
        }
    }

    /// DATA code (1152, 576), Annexes A and B.
    pub fn data() -> Ldpc {
        Ldpc::from_tables(
            576,
            1152,
            include_str!("../data/ldpc_1152_576_info_columns.txt"),
            include_str!("../data/interleaver_1152.txt"),
        )
    }

    /// Short ALE frame code (360, 120), Annex F.
    pub fn short() -> Ldpc {
        Ldpc::from_tables(
            120,
            360,
            include_str!("../data/ldpc_360_120_info_columns.txt"),
            include_str!("../data/interleaver_360.txt"),
        )
    }

    /// Codeword [u | p] with s = Hs u, p_i = s_0 ^ ... ^ s_i.
    pub fn encode(&self, u: &[u8]) -> Vec<u8> {
        assert_eq!(u.len(), self.k);
        let mut cw = u.to_vec();
        let mut acc = 0u8;
        for cols in &self.rows {
            let s = cols.iter().fold(0u8, |a, &c| a ^ u[c]);
            acc ^= s;
            cw.push(acc);
        }
        cw
    }

    /// Codeword bits in transmission order.
    pub fn interleave(&self, cw: &[u8]) -> Vec<u8> {
        self.perm.iter().map(|&p| cw[p]).collect()
    }

    /// LLRs in transmission order -> LLRs in codeword order.
    pub fn deinterleave(&self, llr_tx: &[f64]) -> Vec<f64> {
        self.inv.iter().map(|&j| llr_tx[j]).collect()
    }

    /// Sum-product decoding; llr > 0 means bit 0. Returns (info bits, parity checks satisfied).
    pub fn decode(&self, llr: &[f64], max_iter: usize) -> (Vec<u8>, bool) {
        let ne = self.ev.len();
        let mut v2c: Vec<f64> = self.ev.iter().map(|&v| llr[v]).collect();
        let mut c2v = vec![0.0; ne];
        let mut la = vec![0.0; ne];
        let mut ng = vec![0.0; ne];
        let mut sl = vec![0.0; self.m];
        let mut sn = vec![0.0; self.m];
        let mut tot = vec![0.0; self.n];
        let mut hard: Vec<u8> = llr.iter().map(|&x| (x < 0.0) as u8).collect();
        let mut ok = false;
        for _ in 0..max_iter {
            sl.iter_mut().for_each(|x| *x = 0.0);
            sn.iter_mut().for_each(|x| *x = 0.0);
            for e in 0..ne {
                let t = (v2c[e].clamp(-30.0, 30.0) / 2.0).tanh();
                la[e] = t.abs().max(1e-300).ln();
                ng[e] = (t < 0.0) as u8 as f64;
                sl[self.ec[e]] += la[e];
                sn[self.ec[e]] += ng[e];
            }
            tot.copy_from_slice(llr);
            for e in 0..ne {
                let c = self.ec[e];
                let mag = (sl[c] - la[e]).min(0.0).exp();
                let par = (sn[c] - ng[e]).rem_euclid(2.0);
                let pr = (mag * (1.0 - 2.0 * par)).clamp(-1.0 + 1e-12, 1.0 - 1e-12);
                c2v[e] = 2.0 * pr.atanh();
                tot[self.ev[e]] += c2v[e];
            }
            for v in 0..self.n {
                hard[v] = (tot[v] < 0.0) as u8;
            }
            let mut syn = vec![0u8; self.m];
            for e in 0..ne {
                syn[self.ec[e]] ^= hard[self.ev[e]];
            }
            if syn.iter().all(|&s| s == 0) {
                ok = true;
                break;
            }
            for e in 0..ne {
                v2c[e] = tot[self.ev[e]] - c2v[e];
            }
        }
        (hard[..self.k].to_vec(), ok)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn codewords_satisfy_checks_and_decode() {
        for code in [Ldpc::data(), Ldpc::short()] {
            let u: Vec<u8> = (0..code.k).map(|i| ((i * 7 + 3) % 5 == 0) as u8).collect();
            let cw = code.encode(&u);
            let llr: Vec<f64> = cw
                .iter()
                .map(|&b| if b == 0 { 2.0 } else { -2.0 })
                .collect();
            let (dec, ok) = code.decode(&llr, 10);
            assert!(ok);
            assert_eq!(dec, u);
            let tx = code.interleave(&cw);
            let back: Vec<f64> =
                code.deinterleave(&tx.iter().map(|&b| b as f64).collect::<Vec<_>>());
            assert!(back.iter().zip(&cw).all(|(a, &b)| *a == b as f64));
        }
    }
}
