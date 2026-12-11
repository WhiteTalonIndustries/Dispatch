//! Physical-layer constants (spec 3.1, 4.1, 4.3).

pub const FS: usize = 12_000;
pub const NSYM: usize = 1536; // samples per symbol, 128 ms
pub const M: usize = 64; // tones
pub const BPS: usize = 6; // bits per symbol
pub const F0: f64 = 1000.0; // audio frequency of tone 0
pub const DF: f64 = FS as f64 / NSYM as f64; // 7.8125 Hz
pub const BIN0: usize = 128; // FFT bin of tone 0 for a 1536-point FFT at 12 kHz
pub const FRAME_SYMS: usize = 216;
pub const FRAME_SAMPLES: usize = FRAME_SYMS * NSYM;
pub const SLOT_SAMPLES: usize = 30 * FS;
pub const HOP: usize = NSYM / 8; // coarse search step, 16 ms
pub const BT: f64 = 4.0; // GFSK bandwidth-time product (spec 3.2)
pub const RAMP: usize = NSYM / 8; // 16 ms raised-cosine ramps

pub const SYNC_BLOCK_START: [usize; 3] = [0, 104, 208];
/// Order-8 Costas arrays #0, #40 and #80 (spec 4.3).
pub const SYNC_ARRAYS: [[usize; 8]; 3] = [
    [0, 1, 4, 6, 5, 3, 7, 2],
    [0, 7, 4, 6, 2, 1, 5, 3],
    [1, 6, 5, 3, 7, 4, 0, 2],
];

/// Frame symbol positions of the 24 sync symbols.
pub fn sync_pos() -> [usize; 24] {
    let mut p = [0; 24];
    for b in 0..3 {
        for i in 0..8 {
            p[8 * b + i] = SYNC_BLOCK_START[b] + i;
        }
    }
    p
}

/// Tone of each sync symbol: 8c + 4.
pub fn sync_tones() -> [usize; 24] {
    let mut t = [0; 24];
    for b in 0..3 {
        for i in 0..8 {
            t[8 * b + i] = 8 * SYNC_ARRAYS[b][i] + 4;
        }
    }
    t
}

/// Frame symbol positions of the 192 data symbols, in order.
pub fn data_pos() -> Vec<usize> {
    let s = sync_pos();
    (0..FRAME_SYMS).filter(|i| !s.contains(i)).collect()
}
