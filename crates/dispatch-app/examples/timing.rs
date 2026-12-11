// SPDX-License-Identifier: GPL-3.0-or-later
//! How long the receivers take on one window, against the real-time budget of a station:
//! sub-slot A is decoded between 14.0 s and the RESP/ACK start at 15.5 s.
//!     cargo run --release --example timing -p dispatch-app

use dispatch_core::channel::{add_noise, Rng};
use dispatch_core::ldpc::Ldpc;
use dispatch_core::rx::Receiver;
use dispatch_core::short::{short_audio, FrameType, Info, ShortFrame, ShortReceiver};
use dispatch_core::{ident, FS};
use std::time::Instant;

fn main() {
    let srx = ShortReceiver::new();
    let drx = Receiver::new();
    let f = ShortFrame::new(
        FrameType::Call,
        false,
        5,
        ident::pack("KQ4TGD").unwrap(),
        ident::pack("W1AW").unwrap(),
        Info::None,
    );
    let a = short_audio(&Ldpc::short(), &f);
    let mut y = vec![0.0; (14.0 * FS as f64) as usize];
    y[FS / 2..FS / 2 + a.len()].copy_from_slice(&a);
    add_noise(&mut y, -15.0, &mut Rng::new(1));
    let t = Instant::now();
    let n = srx.receive(&y).len();
    let ts = t.elapsed().as_secs_f64();
    let mut z = vec![0.0; 30 * FS];
    add_noise(&mut z, -15.0, &mut Rng::new(2));
    let t = Instant::now();
    let _ = drx.observe(&z);
    let td = t.elapsed().as_secs_f64();
    println!("short-frame search of sub-slot A: {ts:.2} s ({n} frame); budget 1.5 s");
    println!("DATA search of a noise-only slot: {td:.2} s; budget about 14 s");
    if ts > 1.0 {
        println!("WARNING: this computer may be too slow to answer in sub-slot B on time");
    }
}
