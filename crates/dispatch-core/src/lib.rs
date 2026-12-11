//! # dispatch-core
//!
//! Reference implementation of the **Dispatch** HF text mode (see `SPEC.md`): 64-ary GFSK,
//! LDPC (1152, 576) with CRC-16, Costas synchronisation, the v1 text codec with the public word
//! dictionary, 32-bit station identifiers, payload framing, and the receiver (sync search,
//! drift tracking, carrier removal, noise blanker, three-pass decoding), and the ALE layer
//! (short frames and the CALL/RESP/DATA/POLL/ACK/TERM procedure of spec 8).
//!
//! The crate has no dependencies and does no I/O: audio in and out is `f64` samples at 12 kHz.
//! Licensed under the MIT licence. It MUST NOT depend on GPL code (spec 1.6).

// `x % n == 0` is kept (rather than is_multiple_of) so older toolchains still build.
#![allow(
    unknown_lints,
    clippy::manual_is_multiple_of,
    clippy::needless_range_loop
)]

pub mod ale;
pub mod channel;
pub mod consts;
pub mod crc;
pub mod fft;
pub mod frame;
pub mod ident;
pub mod ldpc;
pub mod resample;
pub mod rx;
pub mod short;
pub mod special;
pub mod textcodec;
pub mod tx;
pub mod util;

pub use consts::*;

/// Payload bits of a DATA frame (spec 5.2).
pub const PAYLOAD_BITS: usize = 560;
