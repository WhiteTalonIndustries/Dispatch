//! DATA-frame payload layout (spec 5.2) and the bit pipeline payload -> tones (spec 4.2).

use crate::crc;
use crate::ident;
use crate::ldpc::Ldpc;
use crate::util::{bits_of, int_of};
use crate::PAYLOAD_BITS;

pub const HDR_BITS: usize = 20;
pub const ID_BITS: usize = 32;

/// Body bits: 476 with a destination identifier (ADDR = 1), 508 without.
pub fn body_bits(addr: bool) -> usize {
    PAYLOAD_BITS - HDR_BITS - ID_BITS * if addr { 2 } else { 1 }
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Header {
    pub ftype: u8,   // 4 bits
    pub version: u8, // 4 bits
    pub profile: u8, // 0 amateur, 1 business
    pub more: u8,    // chained message continues
    pub part: u8,    // 0..7
    pub link: u8,    // 0..63
}

#[derive(Clone, Debug, PartialEq)]
pub struct Payload {
    pub header: Header,
    pub sender: String,
    pub dest: Option<String>,
    pub body: Vec<u8>,
}

#[derive(Debug, PartialEq)]
pub enum FrameError {
    BadIdentifier(String),
    BodyTooLong { bits: usize, max: usize },
}

pub fn build_payload(
    h: &Header,
    sender: &str,
    dest: Option<&str>,
    body: &[u8],
) -> Result<Vec<u8>, FrameError> {
    let addr = dest.is_some();
    let nb = body_bits(addr);
    if body.len() > nb {
        return Err(FrameError::BodyTooLong {
            bits: body.len(),
            max: nb,
        });
    }
    let s = ident::pack(sender).ok_or_else(|| FrameError::BadIdentifier(sender.into()))?;
    let mut p = Vec::with_capacity(PAYLOAD_BITS);
    p.extend(bits_of(h.ftype as u64, 4));
    p.extend(bits_of(h.version as u64, 4));
    p.extend([addr as u8, h.profile, h.more]);
    p.extend(bits_of(h.part as u64, 3));
    p.extend(bits_of(h.link as u64, 6));
    p.extend(bits_of(s as u64, ID_BITS));
    p.extend_from_slice(body);
    p.resize(HDR_BITS + ID_BITS + nb, 0);
    if let Some(d) = dest {
        let dv = ident::pack(d).ok_or_else(|| FrameError::BadIdentifier(d.into()))?;
        p.extend(bits_of(dv as u64, ID_BITS));
    }
    assert_eq!(p.len(), PAYLOAD_BITS);
    Ok(p)
}

pub fn parse_payload(p: &[u8]) -> Option<Payload> {
    if p.len() != PAYLOAD_BITS {
        return None;
    }
    let addr = p[8] == 1;
    let nb = body_bits(addr);
    let header = Header {
        ftype: int_of(&p[0..4]) as u8,
        version: int_of(&p[4..8]) as u8,
        profile: p[9],
        more: p[10],
        part: int_of(&p[11..14]) as u8,
        link: int_of(&p[14..20]) as u8,
    };
    let sender = ident::unpack(int_of(&p[20..52]) as u32)?;
    let body = p[52..52 + nb].to_vec();
    let dest = if addr {
        Some(ident::unpack(int_of(&p[52 + nb..]) as u32)?)
    } else {
        None
    };
    Some(Payload {
        header,
        sender,
        dest,
        body,
    })
}

/// Payload (560 bits) -> 192 data-symbol tones (CRC, LDPC, interleave, 6 bits per tone MSB first).
pub fn encode_frame(code: &Ldpc, payload: &[u8]) -> Vec<u8> {
    assert_eq!(payload.len(), PAYLOAD_BITS);
    let info = crc::add_crc(payload);
    let tx = code.interleave(&code.encode(&info));
    tx.chunks(6).map(|c| int_of(c) as u8).collect()
}

/// All 216 frame tones (sync + data).
pub fn frame_tones(data_tones: &[u8]) -> Vec<u8> {
    let sp = crate::sync_pos();
    let st = crate::sync_tones();
    let dp = crate::data_pos();
    let mut t = vec![0u8; crate::FRAME_SYMS];
    for i in 0..24 {
        t[sp[i]] = st[i] as u8;
    }
    for (i, &p) in dp.iter().enumerate() {
        t[p] = data_tones[i];
    }
    t
}
