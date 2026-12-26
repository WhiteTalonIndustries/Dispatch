// SPDX-License-Identifier: GPL-3.0-or-later
//! Scheduled SWL recordings, on a whole session with a stand-in radio. One test, as the
//! settings folder comes from the environment.

use dispatch_app::air::Air;
use dispatch_app::op::Mode;
use dispatch_app::schedule::{Entry, Schedule};
use dispatch_app::session::{conf_dir, utc, Opener, Session};
use std::time::Duration;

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
fn opener() -> Opener {
    Box::new(|| Ok(Box::new(Quiet) as Box<dyn Air>))
}

/// What the windows do: poll, and start the radio when asked to.
fn run(s: &mut Session, t: f64, secs: f64) {
    let end = utc() + secs;
    loop {
        s.poll();
        s.schedule_poll(t);
        if std::mem::take(&mut s.restart) {
            s.start(opener());
        }
        if utc() >= end {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn records_the_slot_and_goes_back() {
    let home = std::env::temp_dir().join(format!("dispatch-schedule-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::env::set_var("HOME", &home);
    std::env::set_var("USERPROFILE", &home);
    let day = (utc() / 86400.0).floor() * 86400.0 + 86400.0;
    let at = |min: f64| day + 600.0 * 60.0 + min * 60.0; // after 10:00
    let e = Entry { start: 600, len: 30, hz: 9_650_000, demod: "USB".into(), name: "Radio X/1".into(), ..Entry::default() };

    let mut s = Session::new(vec![]);
    s.cfg.set("mode", "JS8");
    s.cfg.set("freq", "7107000");
    s.sched.entries = vec![e.clone()];
    s.start(opener());

    // before it: nothing changes
    run(&mut s, at(-1.0), 0.1);
    assert_eq!(s.mode(), Mode::Js8);
    // the slot
    run(&mut s, at(0.1), 0.8);
    assert_eq!((s.mode(), s.dial_hz(), s.swl_demod().as_str()), (Mode::Swl, Some(9_650_000), "USB"));
    assert!(s.engine.is_some() && s.sched.running().is_some());
    let wav = s.rec.as_ref().unwrap().path().to_path_buf();
    assert!(wav.to_str().unwrap().contains("_9650kHz_SWL-USB_Radio-X-1.wav"), "{wav:?}");
    assert!(s.rec.as_ref().unwrap().seconds() > 0.2);
    // a crash now: the next run finds the old settings
    let again = Session::new(vec![]);
    assert_eq!((again.mode(), again.dial_hz()), (Mode::Js8, Some(7_107_000)));
    // the end
    run(&mut s, at(30.0), 0.3);
    assert_eq!((s.mode(), s.dial_hz()), (Mode::Js8, Some(7_107_000)));
    assert_eq!(s.cfg.get("swl_demod", "AM"), "AM");
    assert!(s.engine.is_some() && s.rec.is_none() && s.sched.running().is_none());
    assert!(std::fs::metadata(&wav).unwrap().len() > 4000);

    // the next day, changing the dial by hand ends it for good, and stands
    let next = |min: f64| at(min) + 86400.0;
    run(&mut s, next(1.0), 0.1);
    assert_eq!(s.mode(), Mode::Swl);
    s.set_freq(Some(6_070_000));
    run(&mut s, next(2.0), 0.1);
    assert!(s.sched.running().is_none() && s.rec.is_none());
    assert_eq!((s.mode(), s.dial_hz()), (Mode::Swl, Some(6_070_000)));
    run(&mut s, next(3.0), 0.1);
    assert!(s.sched.running().is_none());

    // ended early, from a stopped radio: stays stopped. "Once" is then off, also in the file
    s.stop();
    s.cfg.set("mode", "FT8");
    s.cfg.set("freq", "");
    s.sched.entries = vec![Entry { once: true, start: 700, ..e }];
    run(&mut s, at(101.0), 0.1);
    assert!(s.engine.is_some() && s.mode() == Mode::Swl);
    s.schedule_stop();
    run(&mut s, at(102.0), 0.1);
    assert!(s.engine.is_none() && s.mode() == Mode::Ft8 && s.custom_freq().is_none());
    assert!(!Schedule::open(&conf_dir().join("swl-schedule.txt")).entries[0].on);

    // a message being sent is not cut off, a repeating CQ is
    s.sched.entries = vec![Entry { start: 800, hz: 5_000_000, ..Entry::default() }];
    s.cfg.set("call", "N0CALL");
    s.start(opener());
    s.tx_text = "N0CALL TEST".into();
    s.send();
    run(&mut s, at(201.0), 0.1);
    assert_eq!(s.mode(), Mode::Ft8);
    s.shared.as_ref().unwrap().lock().unwrap().tx = None;
    s.repeat = true;
    s.tx_text = "CQ N0CALL EM73".into();
    s.send();
    run(&mut s, at(202.0), 0.1);
    // unless the CQ went on the air just now, in which case it waits for that
    assert!(s.mode() == Mode::Swl || s.transmitting);
    s.stop();
    let _ = std::fs::remove_dir_all(&home);
}
