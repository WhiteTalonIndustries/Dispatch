//! CRC-16/CCITT-FALSE over a bit sequence, MSB first (spec 5.1).

pub fn crc16(bits: &[u8]) -> u16 {
    let mut crc: u16 = 0xFFFF;
    for &b in bits {
        let top = (crc >> 15) & 1;
        crc <<= 1;
        if top ^ (b as u16) != 0 {
            crc ^= 0x1021;
        }
    }
    crc
}

/// payload + 16 CRC bits.
pub fn add_crc(payload: &[u8]) -> Vec<u8> {
    let c = crc16(payload);
    let mut v = payload.to_vec();
    v.extend((0..16).map(|i| ((c >> (15 - i)) & 1) as u8));
    v
}

pub fn crc_ok(bits: &[u8]) -> bool {
    let n = bits.len();
    n >= 16 && crc16(&bits[..n - 16]) as u64 == crate::util::int_of(&bits[n - 16..])
}

#[cfg(test)]
mod tests {
    #[test]
    fn check_value() {
        let bits: Vec<u8> = b"123456789"
            .iter()
            .flat_map(|c| (0..8).map(move |i| (c >> (7 - i)) & 1))
            .collect();
        assert_eq!(super::crc16(&bits), 0x29B1);
    }
}
