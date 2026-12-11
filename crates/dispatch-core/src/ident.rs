//! 32-bit station identifiers (spec 5.3): 1-6 characters 0-9 A-Z, or a 7-character form
//! (4 letters + 3 digits, 3 letters + 4 digits, 2 letters + 5 digits).

const A36: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
const LONG_FORMS: [(u32, u32); 3] = [(4, 3), (3, 4), (2, 5)];

fn short_base() -> [u64; 7] {
    let mut b = [0u64; 7];
    for k in 1..7 {
        b[k] = b[k - 1] + 36u64.pow(k as u32);
    }
    b
}

fn long_base() -> [u64; 4] {
    let mut b = [short_base()[6]; 4];
    for (k, (l, d)) in LONG_FORMS.iter().enumerate() {
        b[k + 1] = b[k] + 26u64.pow(*l) * 10u64.pow(*d);
    }
    b
}

/// Number of valid identifier values; everything at or above it is reserved.
pub fn id_count() -> u64 {
    long_base()[3]
}

pub fn pack(ident: &str) -> Option<u32> {
    let s: Vec<u8> = ident.trim().to_ascii_uppercase().into_bytes();
    let n = s.len();
    if (1..=6).contains(&n) && s.iter().all(|c| A36.contains(c)) {
        let v = s.iter().fold(0u64, |a, c| {
            a * 36 + A36.iter().position(|x| x == c).unwrap() as u64
        });
        return Some((short_base()[n - 1] + v) as u32);
    }
    if n == 7 {
        let lb = long_base();
        for (k, &(nl, nd)) in LONG_FORMS.iter().enumerate() {
            let (lp, dp) = s.split_at(nl as usize);
            if lp.iter().all(|c| c.is_ascii_uppercase())
                && dp.iter().all(|c| c.is_ascii_digit())
                && dp.len() == nd as usize
            {
                let l = lp.iter().fold(0u64, |a, c| a * 26 + (c - b'A') as u64);
                let d: u64 = std::str::from_utf8(dp).unwrap().parse().unwrap();
                return Some((lb[k] + l * 10u64.pow(nd) + d) as u32);
            }
        }
    }
    None
}

pub fn unpack(x: u32) -> Option<String> {
    let x = x as u64;
    let sb = short_base();
    if x < sb[6] {
        let mut k = 1;
        while x >= sb[k] {
            k += 1;
        }
        let mut v = x - sb[k - 1];
        let mut out = vec![b'0'; k];
        for i in (0..k).rev() {
            out[i] = A36[(v % 36) as usize];
            v /= 36;
        }
        return Some(String::from_utf8(out).unwrap());
    }
    let lb = long_base();
    for (k, &(nl, nd)) in LONG_FORMS.iter().enumerate() {
        if lb[k] <= x && x < lb[k + 1] {
            let r = x - lb[k];
            let (mut l, d) = (r / 10u64.pow(nd), r % 10u64.pow(nd));
            let mut letters = vec![b'A'; nl as usize];
            for i in (0..nl as usize).rev() {
                letters[i] = b'A' + (l % 26) as u8;
                l /= 26;
            }
            return Some(format!(
                "{}{:0width$}",
                String::from_utf8(letters).unwrap(),
                d,
                width = nd as usize
            ));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn vectors() {
        assert_eq!(pack("KQ4TGD"), Some(1315412113));
        assert_eq!(pack("kq4tgd"), Some(1315412113));
        assert_eq!(pack("WQAB123"), Some(2636465239));
        assert_eq!(id_count(), 2939312116);
        for s in [
            "A", "ZZZZZZ", "3DA0AB", "W4ABC", "KAE1234", "KA12345", "WRXX123", "123456",
        ] {
            assert_eq!(unpack(pack(s).unwrap()).as_deref(), Some(s));
        }
        for s in ["", "W4ABC/P", "ABCDEFGH", "1234567", "WQAB12X"] {
            assert_eq!(pack(s), None, "{}", s);
        }
        assert_eq!(unpack(u32::MAX), None);
    }
}
