// SPDX-License-Identifier: GPL-3.0-or-later
//! A Winlink call by ARDOP from a whole session: the radio is taken from the engine and given
//! back, and Halt TX ends it. One test, as the settings folder comes from the environment.

use dispatch_app::air::Air;
use dispatch_app::session::{utc, Opener, Session};
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering::SeqCst};
use std::time::Duration;

/// How many have the radio, and how often it was keyed.
static USERS: AtomicI32 = AtomicI32::new(0);
static KEYED: AtomicU32 = AtomicU32::new(0);

struct Radio(u64);
impl Drop for Radio {
    fn drop(&mut self) {
        USERS.fetch_sub(1, SeqCst);
    }
}
impl Air for Radio {
    fn now(&self) -> f64 {
        utc()
    }
    fn capture(&mut self, t0: f64, t1: f64) -> Vec<f64> {
        self.idle_until(t1);
        // faint noise
        (0..((t1 - t0) * 12000.0).round() as usize)
            .map(|_| {
                self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                ((self.0 >> 40) as f64 / (1u64 << 24) as f64 - 0.5) * 0.02
            })
            .collect()
    }
    fn transmit(&mut self, t0: f64, x: &[f64]) {
        self.transmit_until(t0, x, &|| false);
    }
    fn transmit_until(&mut self, _: f64, x: &[f64], cut: &dyn Fn() -> bool) -> bool {
        KEYED.fetch_add(1, SeqCst);
        let end = utc() + x.len() as f64 / 12000.0;
        while utc() < end {
            if cut() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }
    fn idle_until(&mut self, t: f64) {
        std::thread::sleep(Duration::from_secs_f64((t - utc()).clamp(0.0, 1.0)));
    }
}
fn open() -> Opener {
    Box::new(|| {
        assert_eq!(USERS.fetch_add(1, SeqCst), 0, "two at the radio");
        Ok(Box::new(Radio(7)) as Box<dyn Air>)
    })
}

#[test]
fn the_call_borrows_the_radio() {
    let home = std::env::temp_dir().join(format!("dispatch-ardop-{}", std::process::id()));
    std::env::set_var("HOME", &home);
    std::env::set_var("USERPROFILE", &home);
    let mut s = Session::new(vec![]);
    for (k, v) in [("mode", "JS8"), ("call", "N0AAA"), ("grid", "EM73"), ("wl_via", "ardop"), ("wl_them", "N0BBB-10")] {
        s.cfg.set(k, v);
    }
    s.start(open());
    s.mail_start(open());
    assert!(!s.mail.running() && s.status.contains("password"), "{}", s.status);
    assert!(s.engine.is_some());

    s.mail.set_password("x", false).unwrap();
    s.mail_start(open());
    assert_eq!(s.mail.modem(), Some("ARDOP"), "{}", s.status);
    assert!(s.engine.is_none());
    s.start(open());
    assert!(s.engine.is_none(), "it has the radio");
    s.wf_out.clear();
    let start = utc();
    while !s.transmitting {
        assert!(utc() < start + 15.0, "it never called: {}", s.status);
        s.poll();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(utc() > start + 2.5, "it did not listen first");
    assert!(s.wf_out.len() > 15 && s.level_dbfs > -60.0 && s.level_dbfs < -30.0);
    s.halt();
    let halted = utc();
    while !s.restart {
        assert!(utc() < halted + 2.0, "not halted: {}", s.status);
        s.poll();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!s.mail.running() && !s.transmitting);
    assert_eq!((KEYED.load(SeqCst), USERS.load(SeqCst)), (1, 0));
    s.restart = false;
    s.start(open());
    assert!(s.engine.is_some());

    // outside the bands nothing is sent
    s.cfg.set("wl_dial", "1000000");
    s.mail_start(open());
    assert!(!s.mail.running() && s.status.contains("outside"), "{}", s.status);
    s.stop();
    assert_eq!(KEYED.load(SeqCst), 1);
    let _ = std::fs::remove_dir_all(&home);
}
