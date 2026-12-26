// SPDX-License-Identifier: GPL-3.0-or-later AND MIT
//! MD5 (RFC 1321), which Winlink's login and message numbers are made with, and that login.

fn round(s: &mut [u32; 4], block: &[u8]) {
    const SHIFT: [[u32; 4]; 4] = [[7, 12, 17, 22], [5, 9, 14, 20], [4, 11, 16, 23], [6, 10, 15, 21]];
    let m: Vec<u32> = block
        .chunks_exact(4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect();
    let [mut a, mut b, mut c, mut d] = *s;
    for i in 0..64 {
        let (f, g) = match i / 16 {
            0 => (b & c | !b & d, i),
            1 => (d & b | !d & c, (5 * i + 1) % 16),
            2 => (b ^ c ^ d, (3 * i + 5) % 16),
            _ => (c ^ (b | !d), 7 * i % 16),
        };
        let k = (((i + 1) as f64).sin().abs() * 4_294_967_296.0) as u32;
        let x = a.wrapping_add(f).wrapping_add(k).wrapping_add(m[g]);
        (a, d, c) = (d, c, b);
        b = b.wrapping_add(x.rotate_left(SHIFT[i / 16][i % 4]));
    }
    for (s, v) in s.iter_mut().zip([a, b, c, d]) {
        *s = s.wrapping_add(v);
    }
}

pub fn md5(data: &[u8]) -> [u8; 16] {
    let mut s = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476];
    let mut d = data.to_vec();
    d.push(0x80);
    while d.len() % 64 != 56 {
        d.push(0);
    }
    d.extend((data.len() as u64 * 8).to_le_bytes());
    for b in d.chunks_exact(64) {
        round(&mut s, b);
    }
    let mut out = [0; 16];
    for (o, v) in out.chunks_exact_mut(4).zip(s) {
        o.copy_from_slice(&v.to_le_bytes());
    }
    out
}

const SALT: [u8; 64] = [
    77, 197, 101, 206, 190, 249, 93, 200, 51, 243, 93, 237, 71, 94, 239, 138,
    68, 108, 70, 185, 225, 137, 217, 16, 51, 122, 193, 48, 194, 195, 198, 175,
    172, 169, 70, 84, 61, 62, 104, 186, 114, 52, 61, 168, 66, 129, 192, 208,
    187, 249, 232, 193, 41, 113, 41, 45, 240, 16, 29, 228, 208, 228, 61, 20,
];

/// The answer to the "secure login" challenge (";PQ:"): the password itself is never sent.
/// As in wl2k-go (Copyright (c) 2015 Martin Hebnes Pedersen LA5NTA, MIT; see LICENSE-winlink).
pub fn login_response(challenge: &str, password: &str) -> String {
    let sum = md5(&[challenge.as_bytes(), password.as_bytes(), &SALT].concat());
    let n = u32::from_le_bytes([sum[0], sum[1], sum[2], sum[3] & 0x3f]);
    format!("{:08}", n % 100_000_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc_1321_examples() {
        let hex = |s: &str| md5(s.as_bytes()).iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(hex(""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(hex("message digest"), "f96b697d7cb7938d525a2f31aaf161d0");
        assert_eq!(
            hex("12345678901234567890123456789012345678901234567890123456789012345678901234567890"),
            "57edf4a22be3c955ac49da2e2107b67a"
        );
    }

    #[test]
    fn login_as_the_reference_does() {
        assert_eq!(login_response("23753528", "FOOBAR"), "72768415");
        assert_eq!(login_response("23753528", "FooBar"), "95074758");
    }
}
