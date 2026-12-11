//! Short ALE frame (spec 8.3, 8.4): 104-bit payload, LDPC (360, 120), 32-GFSK on tones 16-47,
//! 96 symbols (12.288 s) with Costas sync at symbols 0-7, 44-51 and 88-95 (tone 4c + 2).

use crate::crc;
use crate::fft::Fft;
use crate::ident;
use crate::ldpc::Ldpc;
use crate::rx::{self, bins_at, coarse_search, front_end, gain_normalise, refine_at, Layout};
use crate::special::{ln_i0, logsumexp};
use crate::util::{bits_of, int_of, median};
use crate::{tx, BIN0, DF, F0, FS, NSYM, SYNC_ARRAYS};

pub const S_SYMS: usize = 96;
pub const S_SAMPLES: usize = S_SYMS * NSYM;
pub const S_TONES: usize = 32;
pub const S_BPS: usize = 5;
/// Short-frame tone t is DATA-grid tone TONE0 + t.
pub const TONE0: usize = 16;
pub const S_SYNC_BLOCK_START: [usize; 3] = [0, 44, 88];
pub const S_PAYLOAD_BITS: usize = 104;
/// Offset of sub-slot B from the slot start, in samples (sub-slot A is at 0.5 s, B at 15.5 s).
pub const SUBSLOT: usize = 15 * FS;
const S_MAX_START_S: f64 = 2.5;
const S_LDPC_ITERS: usize = 100;

/// Frame types (spec 8.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameType {
    Data = 0,
    Call = 1,
    Resp = 2,
    Ack = 3,
    Sound = 4,
    Term = 5,
    Poll = 6,
}

impl FrameType {
    pub fn from_u8(v: u8) -> Option<FrameType> {
        use FrameType::*;
        Some(match v {
            0 => Data,
            1 => Call,
            2 => Resp,
            3 => Ack,
            4 => Sound,
            5 => Term,
            6 => Poll,
            _ => return None,
        })
    }
}

/// Priority carried in a CALL (spec 8.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Priority {
    Routine = 0,
    Priority = 1,
    Emergency = 2,
    Test = 3,
}

/// Decoded meaning of the 16-bit info field, by frame type (spec 8.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Info {
    Call { parts: u8, priority: Priority }, // parts 1-8
    Resp { snr_db: i8, accept: bool },      // snr -32..31
    Ack { bitmap: u8, snr_db: i8 },         // bit k (value 1 << k) set when part k is held
    None,
}

/// A short-frame payload (spec 8.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShortFrame {
    pub ftype: FrameType,
    pub version: u8, // 0
    pub business: bool,
    pub link: u8, // 1-63
    pub from: u32,
    pub to: u32,
    pub info: u16,
}

fn snr6(db: i8) -> u16 {
    (db.clamp(-32, 31) as i16 as u16) & 0x3f
}

fn snr_of6(v: u16) -> i8 {
    let v = (v & 0x3f) as i8;
    if v >= 32 {
        v - 64
    } else {
        v
    }
}

impl Info {
    /// The 16-bit info field, most significant bit sent first.
    pub fn pack(&self) -> u16 {
        match *self {
            Info::Call { parts, priority } => {
                (((parts.clamp(1, 8) - 1) as u16) << 13) | ((priority as u16) << 11)
            }
            Info::Resp { snr_db, accept } => (snr6(snr_db) << 10) | ((accept as u16) << 9),
            Info::Ack { bitmap, snr_db } => ((bitmap as u16) << 8) | (snr6(snr_db) << 2),
            Info::None => 0,
        }
    }
}

impl ShortFrame {
    pub fn new(ftype: FrameType, business: bool, link: u8, from: u32, to: u32, info: Info) -> Self {
        ShortFrame {
            ftype,
            version: 0,
            business,
            link,
            from,
            to,
            info: info.pack(),
        }
    }

    /// The info field interpreted for this frame's type.
    pub fn info(&self) -> Info {
        let v = self.info;
        match self.ftype {
            FrameType::Call => Info::Call {
                parts: ((v >> 13) & 7) as u8 + 1,
                priority: match (v >> 11) & 3 {
                    0 => Priority::Routine,
                    1 => Priority::Priority,
                    2 => Priority::Emergency,
                    _ => Priority::Test,
                },
            },
            FrameType::Resp => Info::Resp {
                snr_db: snr_of6(v >> 10),
                accept: (v >> 9) & 1 == 1,
            },
            FrameType::Ack => Info::Ack {
                bitmap: (v >> 8) as u8,
                snr_db: snr_of6(v >> 2),
            },
            _ => Info::None,
        }
    }

    /// 104 payload bits (one bit per byte, MSB first per field).
    pub fn to_bits(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(S_PAYLOAD_BITS);
        b.extend(bits_of(self.ftype as u64, 4));
        b.extend(bits_of(self.version as u64, 2));
        b.extend(bits_of(self.business as u64, 1));
        b.extend(bits_of(self.link as u64, 6));
        b.extend(bits_of(self.from as u64, 32));
        b.extend(bits_of(self.to as u64, 32));
        b.extend(bits_of(self.info as u64, 16));
        b.extend(bits_of(0, 11));
        b
    }

    /// Parse 104 payload bits. Rejects unknown types, other versions, DATA (never short) and
    /// identifiers outside the valid range (spec 5.3).
    pub fn from_bits(b: &[u8]) -> Option<ShortFrame> {
        if b.len() != S_PAYLOAD_BITS {
            return None;
        }
        let ftype = FrameType::from_u8(int_of(&b[0..4]) as u8)?;
        let version = int_of(&b[4..6]) as u8;
        if ftype == FrameType::Data || version != 0 {
            return None;
        }
        let from = int_of(&b[13..45]) as u32;
        let to = int_of(&b[45..77]) as u32;
        if ident::unpack(from).is_none() || ident::unpack(to).is_none() {
            return None;
        }
        Some(ShortFrame {
            ftype,
            version,
            business: b[6] == 1,
            link: int_of(&b[7..13]) as u8,
            from,
            to,
            info: int_of(&b[77..93]) as u16,
        })
    }
}

/// Symbol positions of the 24 short-frame sync symbols.
pub fn s_sync_pos() -> Vec<usize> {
    S_SYNC_BLOCK_START.iter().flat_map(|&s| s..s + 8).collect()
}

/// Short-frame tone (0-31) of each sync symbol: 4c + 2.
pub fn s_sync_tones() -> Vec<usize> {
    SYNC_ARRAYS
        .iter()
        .flat_map(|a| a.iter().map(|&c| 4 * c + 2))
        .collect()
}

/// Symbol positions of the 72 data symbols.
pub fn s_data_pos() -> Vec<usize> {
    let s = s_sync_pos();
    (0..S_SYMS).filter(|i| !s.contains(i)).collect()
}

/// 104 payload bits -> 96 frame tones on the short grid (0-31).
pub fn encode_short(code: &Ldpc, payload: &[u8]) -> Vec<u8> {
    assert_eq!(payload.len(), S_PAYLOAD_BITS);
    let cw = code.interleave(&code.encode(&crc::add_crc(payload)));
    let mut tones = vec![0u8; S_SYMS];
    for (p, t) in s_sync_pos().iter().zip(s_sync_tones()) {
        tones[*p] = t as u8;
    }
    for (i, &p) in s_data_pos().iter().enumerate() {
        tones[p] = int_of(&cw[S_BPS * i..S_BPS * (i + 1)]) as u8;
    }
    tones
}

/// Audio of a short frame (unit amplitude, 12 kHz), from its 96 tones.
pub fn modulate_short(tones: &[u8]) -> Vec<f64> {
    tx::modulate_tones(tones, F0 + TONE0 as f64 * DF)
}

/// Encode and modulate a short frame.
pub fn short_audio(code: &Ldpc, f: &ShortFrame) -> Vec<f64> {
    modulate_short(&encode_short(code, &f.to_bits()))
}

/// A short frame recovered by the receiver.
#[derive(Clone, Debug)]
pub struct ShortDecoded {
    pub frame: ShortFrame,
    pub start: usize,
    pub freq_offset: f64,
    pub snr_db: f64,
}

/// Receiver for short frames.
pub struct ShortReceiver {
    lay: Layout,
    fft: Fft,
    code: Ldpc,
    data_pos: Vec<usize>,
}

impl Default for ShortReceiver {
    fn default() -> Self {
        Self::new()
    }
}

impl ShortReceiver {
    pub fn new() -> ShortReceiver {
        ShortReceiver {
            lay: Layout {
                bin0: BIN0 + TONE0,
                ncols: S_TONES,
                samples: S_SAMPLES,
                sync_pos: s_sync_pos(),
                sync_tones: s_sync_tones(),
                max_start_s: S_MAX_START_S,
            },
            fft: Fft::new(NSYM),
            code: Ldpc::short(),
            data_pos: s_data_pos(),
        }
    }

    pub fn code(&self) -> &Ldpc {
        &self.code
    }

    /// Search a window that starts at the beginning of a sub-slot (at least 15 s long is
    /// typical) and return every distinct short frame that decodes.
    pub fn receive(&self, y: &[f64]) -> Vec<ShortDecoded> {
        let x = front_end(y);
        let mut out: Vec<ShortDecoded> = Vec::new();
        for (tau, d) in coarse_search(&self.fft, &self.lay, &x) {
            let (tau, d) = refine_at(&self.fft, &self.lay, &x, tau, d);
            if tau + S_SAMPLES > x.len() {
                continue;
            }
            if let Some((bits, es)) = self.decode_at(&x, tau, d) {
                if let Some(frame) = ShortFrame::from_bits(&bits) {
                    if !out.iter().any(|o| o.frame == frame) {
                        out.push(ShortDecoded {
                            frame,
                            start: tau,
                            freq_offset: d,
                            snr_db: rx::Receiver::es_to_snr(es),
                        });
                    }
                }
            }
        }
        out
    }

    /// Decode the frame at (tau, d): gain-normalised soft metric, no tracking (12 s frame).
    fn decode_at(&self, x: &[f64], tau: usize, d: f64) -> Option<(Vec<u8>, f64)> {
        let mix = rx::Receiver::mix_table(d);
        let p: Vec<Vec<f64>> = (0..S_SYMS)
            .map(|k| {
                bins_at(&self.fft, x, tau + NSYM * k, &mix, self.lay.bin0, S_TONES)
                    .iter()
                    .map(|c| c.norm_sqr())
                    .collect()
            })
            .collect();
        let p = gain_normalise(&p);
        let pd: Vec<f64> = self
            .data_pos
            .iter()
            .flat_map(|&r| p[r].iter().cloned())
            .collect();
        let n0 = median(&pd) / std::f64::consts::LN_2;
        let sv: Vec<f64> = self
            .lay
            .sync_pos
            .iter()
            .zip(&self.lay.sync_tones)
            .map(|(&s, &t)| p[s][t])
            .collect();
        let es = (median(&sv) / n0 - 1.0).max(0.3);
        let a = 2.0 * es.sqrt();
        let mut llr = Vec::with_capacity(72 * S_BPS);
        let mut z = Vec::with_capacity(16);
        let mut o = Vec::with_capacity(16);
        for &r in &self.data_pos {
            let l: Vec<f64> = p[r].iter().map(|&v| ln_i0(a * (v / n0).sqrt())).collect();
            for k in 0..S_BPS {
                z.clear();
                o.clear();
                for (t, &v) in l.iter().enumerate() {
                    if (t >> (S_BPS - 1 - k)) & 1 == 0 {
                        z.push(v)
                    } else {
                        o.push(v)
                    }
                }
                llr.push((logsumexp(&z) - logsumexp(&o)).clamp(-50.0, 50.0));
            }
        }
        let (dec, _) = self
            .code
            .decode(&self.code.deinterleave(&llr), S_LDPC_ITERS);
        if crc::crc_ok(&dec) {
            Some((dec[..S_PAYLOAD_BITS].to_vec(), es))
        } else {
            None
        }
    }
}
