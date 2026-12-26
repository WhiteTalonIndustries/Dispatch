// SPDX-License-Identifier: GPL-3.0-or-later
//! A scheduled recording with a radio on CAT: an FT-897 played by the test on a
//! pseudo-terminal, set by hand to a frequency other than the dial in Dispatch.
#![cfg(unix)]

use dispatch_app::air::Air;
use dispatch_app::op::Mode;
use dispatch_app::schedule::Entry;
use dispatch_app::session::{utc, Session};
use std::io::{Read, Write};
use std::os::raw::{c_char, c_int};
use std::os::unix::io::FromRawFd;
use std::sync::{Arc, Mutex};
use std::time::Duration;

extern "C" {
    fn posix_openpt(flags: c_int) -> c_int;
    fn grantpt(fd: c_int) -> c_int;
    fn unlockpt(fd: c_int) -> c_int;
    fn ptsname(fd: c_int) -> *const c_char;
}

struct Quiet;
impl Air for Quiet {
    fn now(&self) -> f64 {
        utc()
    }
    fn capture(&mut self, t0: f64, t1: f64) -> Vec<f64> {
        self.idle_until(t1);
        vec![0.01; ((t1 - t0) * 12000.0).round() as usize]
    }
    fn transmit(&mut self, _: f64, _: &[f64]) {}
    fn idle_until(&mut self, t: f64) {
        std::thread::sleep(Duration::from_secs_f64((t - utc()).clamp(0.0, 1.0)));
    }
}

struct Radio {
    on: bool,
    freq: [u8; 4], // BCD, tens of Hz
    mode: u8,
}

fn step(s: &mut Session, t: f64) {
    s.poll();
    s.schedule_poll(t);
    if std::mem::take(&mut s.restart) {
        s.start(Box::new(|| Ok(Box::new(Quiet) as Box<dyn Air>)));
    }
    std::thread::sleep(Duration::from_millis(100));
    s.poll();
}

#[test]
fn tunes_the_radio_and_puts_it_back() {
    let home = std::env::temp_dir().join(format!("dispatch-schedcat-{}", std::process::id()));
    std::env::set_var("HOME", &home);
    let (mut line, name) = unsafe {
        let m = posix_openpt(2); // O_RDWR
        assert!(m >= 0 && grantpt(m) == 0 && unlockpt(m) == 0);
        let n = std::ffi::CStr::from_ptr(ptsname(m)).to_string_lossy().into_owned();
        (std::fs::File::from_raw_fd(m), n)
    };
    // held open, so that the line does not hang up between two uses
    let _hold = std::fs::OpenOptions::new().read(true).write(true).open(&name).unwrap();
    let rig = Arc::new(Mutex::new(Radio { on: true, freq: [0x00, 0x71, 0x10, 0x50], mode: 0x0a }));
    let r = rig.clone();
    std::thread::spawn(move || {
        let mut c = [0u8; 5];
        while line.read_exact(&mut c).is_ok() {
            let mut g = r.lock().unwrap();
            match c[4] {
                _ if !g.on => {}
                0x01 => g.freq.copy_from_slice(&c[..4]),
                0x07 => g.mode = c[0],
                0x03 => {
                    let f = g.freq;
                    let _ = line.write_all(&[f[0], f[1], f[2], f[3], g.mode]);
                }
                _ => {}
            }
        }
    });

    let mut s = Session::new(vec![]);
    for (k, v) in [("mode", "JS8"), ("freq", ""), ("band", "40m"), ("cat_proto", "yaesu5"), ("cat_baud", "4800"), ("ptt_port", name.as_str())] {
        s.cfg.set(k, v);
    }
    assert!(dispatch_app::session::cat_settings(&s.cfg).is_some());
    let dial = s.dial_hz();
    let t = (utc() / 86400.0).floor() * 86400.0 + 86400.0 + 36000.0;
    s.sched.entries = vec![Entry { start: 600, len: 30, hz: 9_650_000, demod: "AM".into(), ..Entry::default() }];

    step(&mut s, t + 5.0);
    assert_eq!(rig.lock().unwrap().freq, [0x00, 0x96, 0x50, 0x00], "{}", s.status);
    assert_eq!(rig.lock().unwrap().mode, 0x04, "AM");
    assert!(s.rec.is_some() && s.mode() == Mode::Swl);
    // the end: the dial as it was in Dispatch, the radio where it really was
    step(&mut s, t + 1800.0);
    assert_eq!((s.mode(), s.dial_hz()), (Mode::Js8, dial));
    assert_eq!(rig.lock().unwrap().freq, [0x00, 0x71, 0x10, 0x50], "{}", s.status);
    assert_ne!(rig.lock().unwrap().mode, 0x04);

    // the next day the radio is switched off: nothing is recorded until it answers
    let t = t + 86400.0;
    rig.lock().unwrap().on = false;
    step(&mut s, t + 5.0);
    assert!(s.rec.is_none(), "{}", s.status);
    rig.lock().unwrap().on = true;
    step(&mut s, t + 6.0);
    assert!(s.rec.is_none(), "too soon to try again");
    step(&mut s, t + 25.0);
    assert!(s.rec.is_some(), "{}", s.status);
    assert_eq!(rig.lock().unwrap().freq, [0x00, 0x96, 0x50, 0x00]);
    step(&mut s, t + 1800.0);
    assert!(s.rec.is_none());
    s.stop();
    let _ = std::fs::remove_dir_all(&home);
}
