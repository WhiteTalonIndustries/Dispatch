// SPDX-License-Identifier: GPL-3.0-or-later
//! JS8 (JS8Call "normal" speed): 15 s slots, 79 symbols of 160 ms, 8-FSK with 6.25 Hz spacing
//! (continuous phase, no Gaussian shaping), three 7x7 Costas arrays [4 2 5 6 1 3 0] at symbols
//! 0, 36 and 72, LDPC (174, 87) carrying a 75-bit frame (12 six-bit characters and a 3-bit
//! transmission type) and a CRC-12. Tones carry the 3-bit words directly (no Gray code); the
//! parity half of the codeword is sent first. Tables from JS8Call (GPL-3.0-or-later).

pub mod message;
mod tables;

use crate::ft8::{candidates, likelihoods, snr_estimate, Waterfall, NN, NSPS, TONE_HZ};
use dispatch_core::FS;
use tables::{MN, NM, PARITY};

pub const COSTAS: [u8; 7] = [4, 2, 5, 6, 1, 3, 0];
const IDENTITY: [u8; 8] = [0, 1, 2, 3, 4, 5, 6, 7];
const LDPC_ITERS: usize = 30;

/// JS8Call's CRC-12: boost::augmented_crc<12, 0xc06> over the 11 bytes, XOR 42.
pub fn crc12(bytes: &[u8; 11]) -> u16 {
    let mut r: u16 = 0;
    for i in 0..88 {
        let b = ((bytes[i / 8] >> (7 - i % 8)) & 1) as u16;
        let top = (r >> 11) & 1;
        r = ((r << 1) | b) & 0xfff;
        if top == 1 {
            r ^= 0xc06;
        }
    }
    r ^ 42
}

/// 12 frame characters and a 3-bit type -> the 87 message bits (one per byte).
fn message_bits(frame: &str, itype: u8) -> Result<[u8; 87], String> {
    let b72 = message::frame_bits(frame).ok_or(format!("not a JS8 frame: '{frame}'"))?;
    let mut bytes = [0u8; 11];
    for (i, &b) in b72.iter().enumerate() {
        bytes[i / 8] |= b << (7 - i % 8);
    }
    bytes[9] = (itype & 7) << 5;
    let crc = crc12(&bytes);
    bytes[9] |= ((crc >> 7) & 0x1f) as u8;
    bytes[10] = ((crc & 0x7f) << 1) as u8;
    let mut m = [0u8; 87];
    for (i, v) in m.iter_mut().enumerate() {
        *v = (bytes[i / 8] >> (7 - i % 8)) & 1;
    }
    Ok(m)
}

/// Codeword [parity (87) | message (87)].
fn codeword(m: &[u8; 87]) -> [u8; 174] {
    let mut cw = [0u8; 174];
    for (i, row) in PARITY.iter().enumerate() {
        let s: u32 = (0..87)
            .map(|j| (((row[j / 8] >> (7 - j % 8)) & 1) & m[j]) as u32)
            .sum();
        cw[i] = (s & 1) as u8;
    }
    cw[87..].copy_from_slice(m);
    cw
}

fn syndrome_errors(cw: &[u8; 174]) -> usize {
    NM.iter()
        .filter(|(n, bits)| {
            bits[..*n as usize]
                .iter()
                .map(|&b| cw[b as usize])
                .fold(0, |a, b| a ^ b)
                == 1
        })
        .count()
}

/// Sum-product decoding over the JS8 code (`llr > 0` favours 1).
fn ldpc_decode(llr: &[f32; 174]) -> Option<[u8; 174]> {
    let mut tov = [[0f32; 3]; 174];
    let mut toc = [[0f32; 7]; 87];
    for _ in 0..LDPC_ITERS {
        let mut cw = [0u8; 174];
        for n in 0..174 {
            cw[n] = (llr[n] + tov[n][0] + tov[n][1] + tov[n][2] > 0.0) as u8;
        }
        if syndrome_errors(&cw) == 0 {
            return cw.contains(&1).then_some(cw);
        }
        for (m, (cnt, bits)) in NM.iter().enumerate() {
            for k in 0..*cnt as usize {
                let n = bits[k] as usize;
                let mut t = llr[n];
                for j in 0..3 {
                    if MN[n][j] as usize != m {
                        t += tov[n][j];
                    }
                }
                toc[m][k] = (-t / 2.0).tanh();
            }
        }
        for n in 0..174 {
            for j in 0..3 {
                let m = MN[n][j] as usize;
                let (cnt, bits) = NM[m];
                let mut t = 1.0f32;
                for k in 0..cnt as usize {
                    if bits[k] as usize != n {
                        t *= toc[m][k];
                    }
                }
                tov[n][j] = -2.0 * t.clamp(-0.999_999, 0.999_999).atanh();
            }
        }
    }
    None
}

/// Frame (12 characters) and type -> 79 tones.
pub fn tones(frame: &str, itype: u8) -> Result<[u8; NN], String> {
    let cw = codeword(&message_bits(frame, itype)?);
    let mut t = [0u8; NN];
    let mut k = 0;
    for (i, v) in t.iter_mut().enumerate() {
        *v = match i {
            0..=6 => COSTAS[i],
            36..=42 => COSTAS[i - 36],
            72..=78 => COSTAS[i - 72],
            _ => {
                let w = cw[k] << 2 | cw[k + 1] << 1 | cw[k + 2];
                k += 3;
                w
            }
        };
    }
    Ok(t)
}

/// Continuous-phase FSK audio (unit amplitude, 12 kHz), tone 0 at `f0_hz`, 2 ms ramps.
pub fn modulate(t: &[u8; NN], f0_hz: f64) -> Vec<f64> {
    let mut x = Vec::with_capacity(NN * NSPS);
    let mut phase = 0.0f64;
    for &tone in t {
        let dphi = 2.0 * std::f64::consts::PI * (f0_hz + tone as f64 * TONE_HZ) / FS as f64;
        for _ in 0..NSPS {
            x.push(phase.sin());
            phase += dphi;
        }
    }
    let r = FS / 500;
    let n = x.len();
    for i in 0..r {
        let w = 0.5 - 0.5 * (std::f64::consts::PI * i as f64 / r as f64).cos();
        x[i] *= w;
        x[n - 1 - i] *= w;
    }
    x
}

/// Audio of a whole message: one 15 s slot per frame, each frame 0.5 s into its slot.
pub fn encode(mycall: &str, grid: &str, text: &str, f0_hz: f64) -> Result<Vec<f64>, String> {
    let frames = message::build(mycall, grid, text)?;
    let slot = (15.0 * FS as f64) as usize;
    let mut x = vec![0.0; slot * frames.len()];
    for (i, (f, t)) in frames.iter().enumerate() {
        let a = modulate(&tones(f, *t)?, f0_hz);
        let s = i * slot + FS / 2;
        x[s..s + a.len()].copy_from_slice(&a);
    }
    Ok(x)
}

/// A decoded JS8 frame.
#[derive(Clone, Debug, PartialEq)]
pub struct Decode {
    pub frame: String, // 12 characters
    pub itype: u8,     // transmission type bits (first 1, last 2, data 4)
    pub text: String,  // as JS8Call shows it
    pub freq_hz: f64,
    pub dt_s: f64,
    pub snr_db: f64,
}

/// Decode every JS8 (normal) frame in a 15 s slot of audio.
pub fn decode(x: &[f64]) -> Vec<Decode> {
    let w = Waterfall::new(x, 3000.0 + 8.0 * TONE_HZ);
    let mut out: Vec<Decode> = Vec::new();
    for c in candidates(&w, 200.0, &[COSTAS; 3]) {
        let l = likelihoods(&w, &c, &IDENTITY);
        let Some(cw) = ldpc_decode(&l) else { continue };
        let m = &cw[87..];
        let mut bytes = [0u8; 11];
        for (i, &b) in m.iter().enumerate() {
            bytes[i / 8] |= b << (7 - i % 8);
        }
        let rx = ((bytes[9] as u16 & 0x1f) << 7) | (bytes[10] as u16 >> 1);
        let itype = bytes[9] >> 5;
        bytes[9] &= 0xe0;
        bytes[10] = 0;
        if crc12(&bytes) != rx {
            continue;
        }
        let frame = message::bits_frame(&m[..72]);
        if out.iter().any(|d| d.frame == frame && d.itype == itype) {
            continue;
        }
        let text = message::unpack(&frame, itype).unwrap_or_else(|| frame.clone());
        let t = tones(&frame, itype).unwrap();
        let start = c.t * NSPS as isize + (c.ts * NSPS / 2) as isize;
        out.push(Decode {
            snr_db: snr_estimate(&w, &c, &t),
            frame,
            itype,
            text,
            freq_hz: (2 * c.f + c.fs) as f64 * TONE_HZ / 2.0,
            dt_s: start as f64 / FS as f64 - 0.5,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use dispatch_core::channel::{add_noise, Rng};

    #[test]
    fn codewords_satisfy_every_check() {
        for (f, t) in [
            ("KQ4TGDabc-+0", 1u8),
            ("000000000000", 0),
            ("zzzzzzzzzzzz", 7),
        ] {
            let cw = codeword(&message_bits(f, t).unwrap());
            assert_eq!(syndrome_errors(&cw), 0, "{f}");
        }
    }

    #[test]
    fn message_through_noise() {
        let frames = message::build("KQ4TGD", "FM16", "W1AW GOOD MORNING FROM NORFOLK").unwrap();
        let mut got = Vec::new();
        for (i, (f, t)) in frames.iter().enumerate() {
            let mut x = vec![0.0; 15 * FS];
            let a = modulate(&tones(f, *t).unwrap(), 1100.0);
            x[FS / 2..FS / 2 + a.len()].copy_from_slice(&a);
            add_noise(&mut x, -16.0, &mut Rng::new(30 + i as u64));
            let d = decode(&x);
            assert_eq!(d.len(), 1, "frame {i}: {d:?}");
            assert_eq!((&d[0].frame, d[0].itype), (f, *t));
            assert!((d[0].freq_hz - 1100.0).abs() < 3.2);
            got.push(d[0].text.clone());
        }
        assert_eq!(got.concat(), "KQ4TGD: W1AW GOOD MORNING FROM NORFOLK ");
    }

    #[test]
    fn ft8_and_js8_do_not_cross_decode() {
        let mut x = vec![0.0; 15 * FS];
        let a =
            crate::ft8::encode("CQ KQ4TGD FM16", 1000.0, &mut crate::ft8::CallHash::new()).unwrap();
        x[FS / 2..FS / 2 + a.len()].copy_from_slice(&a);
        add_noise(&mut x, -10.0, &mut Rng::new(3));
        assert!(decode(&x).is_empty());
        let mut y = vec![0.0; 15 * FS];
        let f = message::heartbeat("KQ4TGD", "FM16", Some("CQ CQ CQ")).unwrap();
        let b = modulate(&tones(&f, 3).unwrap(), 1000.0);
        y[FS / 2..FS / 2 + b.len()].copy_from_slice(&b);
        add_noise(&mut y, -10.0, &mut Rng::new(4));
        assert!(crate::ft8::decode(&y, &mut crate::ft8::CallHash::new()).is_empty());
        assert_eq!(decode(&y)[0].text, "KQ4TGD: @ALLCALL CQ CQ CQ FM16");
    }
}
