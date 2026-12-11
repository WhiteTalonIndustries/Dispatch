// SPDX-License-Identifier: GPL-3.0-or-later
//! Stations against each other in the simulator (virtual time).

use dispatch_app::cli::{simulate, SAMPLE_TEXT};
use dispatch_app::sim::Ether;
use dispatch_app::station::{Event, Station};
use dispatch_core::ale::Outcome;
use dispatch_core::short::Priority;
use std::sync::atomic::AtomicBool;
use std::sync::Mutex;

#[test]
fn two_stations_exchange_a_message() {
    let r = simulate(
        "KQ4TGD",
        "W1AW",
        SAMPLE_TEXT,
        "awgn",
        -12.0,
        1,
        Priority::Routine,
    )
    .unwrap();
    assert_eq!(r.outcome, Some(Outcome::Delivered));
    assert_eq!(r.received.as_deref(), Some(SAMPLE_TEXT));
    assert!(r.lines.iter().any(|l| l.contains("TX  RESP W1AW > KQ4TGD")));
    assert!(r.lines.iter().any(|l| l.contains("TX  TERM")));
}

#[test]
fn exchange_through_fading() {
    let r = simulate(
        "KQ4TGD",
        "WQAB123",
        SAMPLE_TEXT,
        "moderate",
        -10.0,
        2,
        Priority::Emergency,
    )
    .unwrap();
    assert_eq!(r.outcome, Some(Outcome::Delivered));
    assert_eq!(r.received.as_deref(), Some(SAMPLE_TEXT));
}

#[test]
fn no_automatic_reply_without_answer() {
    // The addressee only monitors (spec 2.6: automatic replies off by default): the sender
    // calls 5 times and gives up, and the monitor logs each CALL.
    let ether = Ether::new(2, &[], -5.0, 600.0, 3);
    let heard = Mutex::new(0);
    let sent = Mutex::new(None);
    let stop = AtomicBool::new(false);
    let log_rx = |_: f64, e: &Event| {
        if let Event::HeardShort { desc, .. } = e {
            assert!(desc.starts_with("CALL"));
            *heard.lock().unwrap() += 1;
        }
        if let Event::Sent(_) = e {
            panic!("monitor transmitted");
        }
    };
    let log_tx = |_: f64, e: &Event| {
        if let Event::Done { outcome, slots } = e {
            *sent.lock().unwrap() = Some((*outcome, *slots));
        }
    };
    std::thread::scope(|sc| {
        sc.spawn(|| {
            let mut m = Station::new(Box::new(ether.air(1)), "W1AW", false, &log_rx).unwrap();
            m.listen(false, Some(7), &stop);
        });
        let mut s = Station::new(Box::new(ether.air(0)), "KQ4TGD", false, &log_tx).unwrap();
        let out = s.send("W1AW", "TEST", Priority::Test, false).unwrap();
        assert_eq!(out, Outcome::NoAnswer);
    });
    assert_eq!(*sent.lock().unwrap(), Some((Outcome::NoAnswer, 5)));
    assert_eq!(*heard.lock().unwrap(), 5);
}

#[test]
fn channel_check_waits_for_a_busy_channel() {
    // Station 0 sends a message to station 1; station 2 wants to call and must wait.
    let ether = Ether::new(3, &[], -5.0, 900.0, 4);
    let notes = Mutex::new(Vec::<(f64, String)>::new());
    let stop = AtomicBool::new(false);
    let quiet = |_: f64, _: &Event| {};
    let log_c = |t: f64, e: &Event| {
        if let Event::Note(n) = e {
            notes.lock().unwrap().push((t, n.clone()));
        }
        if let Event::Sent(s) = e {
            notes.lock().unwrap().push((t, s.clone()));
        }
    };
    std::thread::scope(|sc| {
        let rx = sc.spawn(|| {
            let mut b = Station::new(Box::new(ether.air(1)), "W1AW", false, &quiet).unwrap();
            b.listen(true, Some(14), &stop);
        });
        let c = sc.spawn(|| {
            let mut c = Station::new(Box::new(ether.air(2)), "N0CALL", false, &log_c).unwrap();
            c.channel_check(20)
        });
        let mut a = Station::new(Box::new(ether.air(0)), "KQ4TGD", false, &quiet).unwrap();
        assert_eq!(
            a.send("W1AW", SAMPLE_TEXT, Priority::Routine, false)
                .unwrap(),
            Outcome::Delivered
        );
        drop(a);
        let t = c.join().unwrap().expect("channel never cleared");
        rx.join().unwrap();
        // the exchange takes 6 slots (180 s); the channel is clear for two slots after it
        assert!(t >= 240.0, "called at {t}");
    });
    assert!(notes
        .lock()
        .unwrap()
        .iter()
        .any(|(_, n)| n == "channel busy"));
}

#[test]
fn bulletin_heard_by_a_monitor() {
    let ether = Ether::new(2, &[], -10.0, 300.0, 9);
    let heard = Mutex::new(Vec::<String>::new());
    let stop = AtomicBool::new(false);
    let log_rx = |_: f64, e: &Event| {
        if let Event::HeardData { from, to, text, .. } = e {
            assert_eq!(to, &None);
            heard.lock().unwrap().push(format!("{from}: {text}"));
        }
    };
    let quiet = |_: f64, _: &Event| {};
    std::thread::scope(|sc| {
        let rx = sc.spawn(|| {
            let mut m = Station::new(Box::new(ether.air(1)), "W1AW", false, &log_rx).unwrap();
            m.listen(false, Some(4), &stop);
        });
        let mut s = Station::new(Box::new(ether.air(0)), "KQ4TGD", false, &quiet).unwrap();
        assert_eq!(
            s.bulletin("NET TONIGHT 2000 LOCAL ON 7.1025", 2, false)
                .unwrap(),
            2
        );
        drop(s);
        rx.join().unwrap();
    });
    let h = heard.lock().unwrap();
    assert_eq!(h.len(), 2, "{h:?}");
    assert!(
        h.iter()
            .all(|l| l == "KQ4TGD: NET TONIGHT 2000 LOCAL ON 7.1025"),
        "{h:?}"
    );
}

#[test]
fn websdr_style_recording_is_scanned() {
    use dispatch_app::modes::{resample, scan_dispatch, shift};
    use dispatch_core::channel::{add_noise, Rng};
    use dispatch_core::frame::{build_payload, encode_frame, Header};
    use dispatch_core::ldpc::Ldpc;
    use dispatch_core::textcodec::{encode_text, Model};
    use dispatch_core::{tx, FS};
    let m = Model::v1();
    let h = Header {
        ftype: 0,
        version: 0,
        profile: 0,
        more: 0,
        part: 0,
        link: 0,
    };
    let p = build_payload(
        &h,
        "KQ4TGD",
        None,
        &encode_text("TEST BULLETIN DE KQ4TGD", &m).unwrap(),
    )
    .unwrap();
    let a = tx::modulate(&encode_frame(&Ldpc::data(), &p));
    // 75 s of "SDR audio" with the frame twice at odd times, 20 Hz high, at 8 kHz
    let mut x = vec![0.0; 75 * FS];
    for t0 in [7.3, 37.3] {
        let s = (t0 * FS as f64) as usize;
        x[s..s + a.len()]
            .iter_mut()
            .zip(&a)
            .for_each(|(v, s)| *v += s);
    }
    let mut x = shift(&x, 20.0);
    add_noise(&mut x, -12.0, &mut Rng::new(5));
    let x8: Vec<f64> = resample_from_12k(&x, 8000.0);
    let back = shift(&resample(&x8, 8000.0), -20.0);
    let found = scan_dispatch(&back);
    assert_eq!(
        found.len(),
        2,
        "{:?}",
        found.iter().map(|f| &f.line).collect::<Vec<_>>()
    );
    for (f, t0) in found.iter().zip([7.3, 37.3]) {
        assert!((f.t_s - t0).abs() < 0.05, "{} vs {t0}", f.t_s);
        assert!(
            f.line
                .ends_with("KQ4TGD > all part 0 link 0: TEST BULLETIN DE KQ4TGD"),
            "{}",
            f.line
        );
    }
}

/// 12 kHz -> `rate`: `resample` converts a given rate to 12 kHz, so declaring the input to be at
/// 12k * 12k / rate gives `rate` output samples per real second.
fn resample_from_12k(x: &[f64], rate: f64) -> Vec<f64> {
    // resample() converts `rate` -> 12 kHz; scale time instead: treat x as if sampled at
    // 12 kHz * 12 kHz / rate and convert that to 12 kHz, which yields `rate` samples per second.
    dispatch_app::modes::resample(x, 12_000.0 * 12_000.0 / rate)
}
