// SPDX-License-Identifier: GPL-3.0-or-later
//! The station's view of the radio: UTC time, receive windows and transmissions, all at 12 kHz.
//! Implemented by the simulator (`sim::SimAir`) and by the hardware layer (`dispatch-radio`).

/// Slot length (spec 8.1).
pub const SLOT_S: f64 = 30.0;
/// Short frames start 0.5 s into sub-slot A or B; DATA frames 0.5 s into the slot.
pub const SUB_A_S: f64 = 0.5;
pub const SUB_B_S: f64 = 15.5;
/// Receive windows for short frames. A frame that starts up to 1 s late (spec 8.1) ends by
/// 13.8 s (A) or 28.8 s (B), so the windows close at 14.0 s and 29.0 s, which leaves 1.5 s to
/// decode before the reply in sub-slot B (15.5 s) or the next slot's transmission (30.5 s).
pub const A_WINDOW_END_S: f64 = 14.0;
pub const B_WINDOW_END_S: f64 = 29.0;

pub trait Air {
    /// UTC now, seconds since the Unix epoch (or virtual time in the simulator).
    fn now(&self) -> f64;
    /// Receive audio for [t0, t1) at 12 kHz, waiting until t1 has passed. Samples the device did
    /// not deliver are 0.
    fn capture(&mut self, t0: f64, t1: f64) -> Vec<f64>;
    /// Transmit 12 kHz audio (unit amplitude) starting at UTC t0, keying PTT around it; returns
    /// when the transmission has ended. Starts at once if t0 has already passed.
    fn transmit(&mut self, t0: f64, x: &[f64]);
    /// Like `transmit`, but stops soon after `cut` turns true; returns whether it was cut short.
    /// A radio that can't stop partway (the simulator) only looks at `cut` before it starts.
    fn transmit_until(&mut self, t0: f64, x: &[f64], cut: &dyn Fn() -> bool) -> bool {
        if cut() {
            return true;
        }
        self.transmit(t0, x);
        false
    }
    /// Wait until UTC t.
    fn idle_until(&mut self, t: f64);
}

/// A borrowed radio is a radio (for handing one to a `Station` for a while).
impl<T: Air + ?Sized> Air for &mut T {
    fn now(&self) -> f64 {
        (**self).now()
    }
    fn capture(&mut self, t0: f64, t1: f64) -> Vec<f64> {
        (**self).capture(t0, t1)
    }
    fn transmit(&mut self, t0: f64, x: &[f64]) {
        (**self).transmit(t0, x)
    }
    fn transmit_until(&mut self, t0: f64, x: &[f64], cut: &dyn Fn() -> bool) -> bool {
        (**self).transmit_until(t0, x, cut)
    }
    fn idle_until(&mut self, t: f64) {
        (**self).idle_until(t)
    }
}

/// Start of the slot containing t.
pub fn slot_start(t: f64) -> f64 {
    (t / SLOT_S).floor() * SLOT_S
}

/// Start of the next slot after t (t itself if t is a slot start).
pub fn next_slot(t: f64) -> f64 {
    let s = slot_start(t);
    if (t - s).abs() < 1e-9 {
        s
    } else {
        s + SLOT_S
    }
}

/// HH:MM:SS of a UTC time (or of virtual time).
pub fn hms(t: f64) -> String {
    let s = t.max(0.0) as u64 % 86400;
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}
