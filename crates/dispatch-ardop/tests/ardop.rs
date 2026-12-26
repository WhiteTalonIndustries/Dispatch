// SPDX-License-Identifier: GPL-3.0-or-later
//! The reference recordings (made by ardopcf, and real gateways off the air), and whole contacts
//! between two stations over a simulated half-duplex channel.

use dispatch_ardop::{Bandwidth, Event, State, Station, FS};
use dispatch_core::channel::{noise_sigma, preset, Link, Rng};
use std::io::Read;

fn wav(name: &str) -> Vec<f64> {
    let p = format!("{}/tests/audio/{name}", env!("CARGO_MANIFEST_DIR"));
    let mut b = Vec::new();
    flate2::read::GzDecoder::new(std::fs::File::open(p).unwrap())
        .read_to_end(&mut b)
        .unwrap();
    let i = b.windows(4).position(|w| w == b"data").unwrap() + 8;
    b[i..]
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]) as f64 / 32767.0)
        .collect()
}

#[test]
fn reference_recordings_decode() {
    let list = include_str!("audio/expected.txt");
    let (mut n, mut compared) = (0, 0);
    let mut bad = Vec::new();
    for l in list.lines().filter(|l| !l.starts_with('#')) {
        let mut w = l.split(' ');
        let (file, want, payload) = (w.next().unwrap(), w.next().unwrap(), w.next().unwrap_or(""));
        if want == "-" {
            continue; // ardopcf couldn't either: no requirement
        }
        let mut s = Station::new("W3XYZ", "FM18").unwrap();
        let mut x = wav(file);
        x.extend(vec![0.0; 6000]);
        // the core looks for signals once its clock is past the first seconds
        s.rx(&x, 1_000_000 + x.len() as u64);
        let ev = s.events();
        let got = ev.iter().find_map(|e| match e {
            Event::Frame { name, data, .. } => {
                let hex: String = data.iter().map(|b| format!("{b:02x}")).collect();
                Some((*name, hex))
            }
            _ => None,
        });
        n += 1;
        match got {
            Some((name, hex)) if name == want => {
                // (control frames carry callsigns in six-bit code, and the list has them as text)
                if !payload.is_empty() && !file.starts_with("control") {
                    compared += 1;
                    if !hex.eq_ignore_ascii_case(payload) {
                        bad.push(format!("{file}: want data {payload}, got {hex}"));
                    }
                }
            }
            _ => bad.push(format!("{file}: want {want}, got {got:?} ({ev:?})")),
        }
    }
    println!("{n} recordings, the data of {compared} compared");
    assert!(n >= 18, "{n} recordings");
    assert!(compared > 0, "no data compared");
    assert!(bad.is_empty(), "{bad:#?}");
}

/// Two stations on one frequency: what each hears is the other's signal through a fading path,
/// plus noise; a station hears nothing while it sends.
struct Air {
    st: [Station; 2],
    /// Being sent: (samples, how many are gone, wait before the first).
    tx: [Option<(Vec<f64>, usize, usize)>; 2],
    links: [Link; 2],
    rng: Rng,
    sigma: f64,
    now: u64,
    ev: [Vec<Event>; 2],
    frames: Vec<(u64, usize, &'static str)>,
}

const TICK: usize = 480; // 40 ms
/// Keying and sound card delay before a transmission starts, samples.
const KEY_DELAY: usize = 3000;

impl Air {
    fn new(path: &str, snr_db: f64, bw: Bandwidth, seed: u64) -> Air {
        let mut rng = Rng::new(seed);
        let p = preset(path).unwrap();
        let links = [
            Link::new(&p, 1500.0, 12.0, &mut rng),
            Link::new(&p, 1500.0, -20.0, &mut rng),
        ];
        let mut a = Station::new("K1ABC", "FN42").unwrap();
        let mut b = Station::new("W3XYZ-7", "FM18").unwrap();
        a.configure(bw, false, 90);
        b.configure(bw, true, 90);
        Air {
            st: [a, b],
            tx: [None, None],
            links,
            rng,
            sigma: noise_sigma(snr_db),
            now: 1_000_000,
            ev: [vec![], vec![]],
            frames: vec![],
        }
    }

    fn tick(&mut self) {
        let t0 = self.now;
        self.now += TICK as u64;
        let mut air = [vec![0.0; TICK], vec![0.0; TICK]]; // from each
        let mut busy = [false; 2];
        for i in 0..2 {
            if let Some((x, done, wait)) = &mut self.tx[i] {
                busy[i] = true;
                for v in air[i].iter_mut() {
                    if *wait > 0 {
                        *wait -= 1;
                    } else if *done < x.len() {
                        *v = x[*done];
                        *done += 1;
                    }
                }
                if *done == x.len() {
                    self.tx[i] = None;
                    self.st[i].tx_done(self.now);
                }
            }
        }
        for i in 0..2 {
            if !busy[i] {
                let mut y = air[1 - i].clone();
                for v in y.iter_mut() {
                    *v = (*v + self.sigma * self.rng.normal()) * 0.2;
                }
                self.st[i].rx(&y, self.now);
            }
            self.st[i].timer(self.now);
            if self.tx[i].is_none() {
                if let Some(t) = self.st[i].take_tx(self.now) {
                    self.frames.push((t0, i, t.name));
                    let at = (self.now as usize + KEY_DELAY) as f64 / FS as f64;
                    let n = t.audio.len();
                    let mut x = self.links[i].apply(&t.audio, at);
                    x.resize(n + 240, 0.0);
                    self.tx[i] = Some((x, 0, KEY_DELAY));
                }
            }
            let e = self.st[i].events();
            self.ev[i].extend(e);
        }
    }

    fn until(&mut self, secs: f64, mut f: impl FnMut(&Air) -> bool) -> bool {
        let end = self.now + (secs * FS as f64) as u64;
        while self.now < end {
            self.tick();
            if f(self) {
                return true;
            }
        }
        false
    }

    fn got(&self, i: usize) -> Vec<u8> {
        self.ev[i]
            .iter()
            .filter_map(|e| match e {
                Event::Data(d) => Some(d.clone()),
                _ => None,
            })
            .flatten()
            .collect()
    }

    fn connect(&mut self) -> bool {
        self.st[0].connect("w3xyz-7", self.now).unwrap();
        self.until(60.0, |a| {
            a.st.iter()
                .all(|s| matches!(s.state(), State::Connected { .. }))
        })
    }
}

fn text(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 31 + (i >> 8) * 7) as u8).collect()
}

/// Connect, send both ways, end; returns the seconds the data took.
fn contact(path: &str, snr_db: f64, bw: Bandwidth, bytes: usize, seed: u64) -> Result<f64, String> {
    let mut a = Air::new(path, snr_db, bw, seed);
    if !a.connect() {
        return Err(format!("no connection: {:?}", a.frames));
    }
    let (up, down) = (text(bytes), b"ROGER, GOT IT ALL".to_vec());
    let t = a.now;
    assert_eq!(a.st[0].send(&up, t), up.len());
    if !a.until(900.0, |a| a.got(1).len() >= up.len()) {
        return Err(format!("{} of {bytes} bytes", a.got(1).len()));
    }
    let took = (a.now - t) as f64 / FS as f64;
    assert!(a.got(1) == up, "changed on the way");
    a.st[1].send(&down, a.now);
    if !a.until(120.0, |a| a.got(0).len() >= down.len()) {
        return Err("no answer".into());
    }
    assert_eq!(a.got(0), down);
    if !a.until(30.0, |a| a.st[1].pending() == 0) {
        return Err("answer not confirmed".into());
    }
    a.st[0].disconnect(a.now);
    if !a.until(60.0, |a| a.st.iter().all(|s| s.state() == State::Idle)) {
        return Err("didn't end".into());
    }
    for e in &a.ev {
        assert!(e.contains(&Event::Disconnected), "{e:?}");
    }
    let hz = bw as u32;
    let from = |i: usize, call: &str| {
        a.ev[i].contains(&Event::Connected {
            call: call.into(),
            hz,
        })
    };
    assert!(from(0, "W3XYZ-7") && from(1, "K1ABC"), "{:?}", a.ev[0]);
    Ok(took)
}

#[test]
fn contacts_at_every_bandwidth() {
    for bw in Bandwidth::ALL {
        let t = contact("awgn", 15.0, bw, 1500, 3).unwrap_or_else(|e| panic!("{bw:?}: {e}"));
        println!("{bw:?}: 1500 bytes in {t:.0} s, {:.0} bit/s", 12_000.0 / t);
    }
}

#[test]
fn contacts_through_fading() {
    let runs: Vec<_> = [("good", 10.0), ("moderate", 10.0), ("moderate", 5.0)]
        .into_iter()
        .flat_map(|c| (1..=4).map(move |s| (c, s)))
        .collect();
    let out: Vec<_> = std::thread::scope(|sc| {
        let h: Vec<_> = runs
            .iter()
            .map(|&((p, snr), seed)| {
                sc.spawn(move || (p, snr, seed, contact(p, snr, Bandwidth::Hz500, 600, seed)))
            })
            .collect();
        h.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let mut ok = 0;
    for (p, snr, seed, r) in &out {
        println!("{p} {snr} dB #{seed}: {r:?}");
        ok += r.is_ok() as usize;
    }
    assert!(ok >= out.len() - 2, "{ok} of {}", out.len());
}

#[test]
fn an_unanswered_call_gives_up() {
    let mut a = Air::new("awgn", 10.0, Bandwidth::Hz500, 1);
    a.st[0].max_calls = 4;
    a.st[0].connect("N0BODY", a.now).unwrap();
    assert!(a.until(60.0, |a| a.ev[0].contains(&Event::NoAnswer)));
    assert_eq!(a.st[0].state(), State::Idle);
    let calls = a.frames.len();
    assert_eq!(calls, 4, "{:?}", a.frames);
    a.until(20.0, |_| false);
    assert_eq!(a.frames.len(), calls, "still sending");
}

#[test]
fn stations_that_do_not_listen_do_not_answer() {
    let mut a = Air::new("awgn", 10.0, Bandwidth::Hz500, 1);
    a.st[1].configure(Bandwidth::Hz500, false, 90);
    a.st[0].max_calls = 3;
    assert!(!a.connect());
    assert!(a.frames.iter().all(|f| f.1 == 0));
}

#[test]
fn aborting_is_silent() {
    let mut a = Air::new("awgn", 10.0, Bandwidth::Hz500, 1);
    assert!(a.connect());
    a.st[0].send(&text(3000), a.now);
    a.until(20.0, |_| false);
    a.tx[0] = None;
    a.st[0].abort(a.now);
    assert_eq!(a.st[0].state(), State::Idle);
    assert_eq!(a.st[0].pending(), 0);
    let n = a.frames.iter().filter(|f| f.1 == 0).count();
    // the other side goes on asking for a while; we answer nothing but its goodbye
    a.until(10.0, |_| false);
    assert_eq!(a.frames.iter().filter(|f| f.1 == 0).count(), n);
}

#[test]
fn both_sides_identify_in_a_long_contact() {
    let mut a = Air::new("awgn", 15.0, Bandwidth::Hz500, 5);
    for s in a.st.iter_mut() {
        s.identify_every(120 * FS); // instead of 9 minutes
    }
    assert!(a.connect());
    let up = text(12_000);
    a.st[0].send(&up, a.now);
    assert!(a.until(1300.0, |a| a.got(1).len() >= up.len()));
    assert!(a.got(1) == up);
    let ids = |i: usize, call: &str| {
        a.ev[i]
            .iter()
            .filter(|e| matches!(e, Event::Id { call: c, .. } if c == call))
            .count()
    };
    let mins = a.now as f64 / FS as f64 / 60.0;
    println!("{} and {} IDs in {mins:.1} min", ids(1, "K1ABC"), ids(0, "W3XYZ-7"));
    assert!(ids(1, "K1ABC") >= 2 && ids(0, "W3XYZ-7") >= 2);
}

#[test]
fn bad_callsigns_are_refused() {
    assert!(Station::new("", "FN42").is_err());
    assert!(Station::new("THISISTOOLONG", "FN42").is_err());
    assert!(Station::new("K1ABC", "").is_ok());
    let mut s = Station::new("K1ABC", "FN42").unwrap();
    assert!(s.connect("NOT A CALL", 1).is_err());
    assert_eq!(s.state(), State::Idle);
}

/// Another contact on the frequency: its frames are shown, and change nothing in ours.
#[test]
fn other_contacts_are_left_alone() {
    let mut other = Air::new("awgn", 20.0, Bandwidth::Hz500, 2);
    other.st = [Station::new("N5DEF", "").unwrap(), Station::new("W3XYZ-7", "").unwrap()];
    other.st[1].configure(Bandwidth::Hz500, true, 90);
    assert!(other.connect());
    other.until(5.0, |_| false);
    // its DISC, as it goes out
    other.st[0].disconnect(other.now);
    let mut disc = None;
    for _ in 0..200 {
        if let Some(t) = other.st[0].take_tx(other.now) {
            if t.name == "DISC" {
                disc = Some(t.audio);
                break;
            }
            other.st[0].tx_done(other.now);
        }
        other.now += 1200;
        other.st[0].timer(other.now);
    }
    let disc = disc.expect("no DISC sent");

    let mut a = Air::new("awgn", 20.0, Bandwidth::Hz500, 1);
    assert!(a.connect());
    a.until(5.0, |a| a.tx.iter().all(|t| t.is_none()));
    let mut x = disc;
    x.extend(vec![0.0; 6000]);
    for c in x.chunks(TICK) {
        a.now += TICK as u64;
        a.st[1].rx(c, a.now);
    }
    let e = a.st[1].events();
    let heard = e.iter().any(|e| matches!(e, Event::Frame { name: "DISC", .. }));
    assert!(heard, "{e:?}");
    assert!(!e.contains(&Event::Disconnected));
    assert!(matches!(a.st[1].state(), State::Connected { .. }));
}

/// Noise must never crash it or key the transmitter.
#[test]
fn noise_does_nothing() {
    let mut s = Station::new("K1ABC", "FN42").unwrap();
    s.configure(Bandwidth::Hz2000, true, 90);
    let mut r = Rng::new(9);
    let mut now = 0;
    for _ in 0..3000 {
        let x: Vec<f64> = (0..1200).map(|_| 0.3 * r.normal()).collect();
        now += 1200;
        s.rx(&x, now);
        s.timer(now);
        assert!(s.take_tx(now).is_none());
        s.events();
    }
}
