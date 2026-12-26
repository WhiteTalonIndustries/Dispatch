// SPDX-License-Identifier: GPL-3.0-or-later
//! A Winlink call by ARDOP, on Dispatch's own radio and sound (the modem is `dispatch-ardop`).

use crate::air::Air;
use crate::mercury::Progress;
use crate::winlink::{Event as Mail, Exchange};
use dispatch_ardop::{Bandwidth, Event, State, Station, FS};

/// The widths ARDOP has, Hz.
pub const WIDTHS: [u32; 4] = [200, 500, 1000, 2000];
/// Received audio is taken in pieces this long, a waterfall row each.
const PIECE_S: f64 = crate::op::ROW_S;
/// Listen this long before calling, and wait this long for a busy frequency to clear.
const LISTEN_S: f64 = 3.0;
const BUSY_S: f64 = 30.0;
/// End a contact in which nothing was sent either way for this long.
const IDLE_S: u32 = 120;

/// Whom to call, and how.
pub struct Target<'a> {
    pub me: &'a str,
    pub grid: &'a str,
    pub them: &'a str,
    pub hz: u32,
    /// Call only when the frequency is clear.
    pub polite: bool,
}

/// The modem joined to the radio.
struct Link<'a> {
    st: Station,
    air: &'a mut dyn Air,
    /// Given the received audio, for the waterfall.
    heard: &'a mut dyn FnMut(&[f64]),
    /// UTC up to which audio has been taken, and that of clock 0.
    t: f64,
    t0: f64,
    ptt: bool,
    snr: Option<f64>,
    /// The frame sent last.
    last: &'static str,
}

impl<'a> Link<'a> {
    fn new(st: Station, air: &'a mut dyn Air, heard: &'a mut dyn FnMut(&[f64])) -> Link<'a> {
        let t = air.now();
        // the modem looks for signals once its clock is past the first seconds
        Link { st, air, heard, t, t0: t - 60.0, ptt: false, snr: None, last: "" }
    }

    fn clock(&self, t: f64) -> u64 {
        ((t - self.t0) * FS as f64) as u64
    }

    /// Hear one piece, and send what the modem has to say. `stop` cuts a transmission off and
    /// ends the contact at once.
    fn step(&mut self, on: &mut dyn FnMut(Progress), stop: &dyn Fn() -> bool) -> Vec<Event> {
        let t = self.t + PIECE_S;
        let x = self.air.capture(self.t, t);
        self.t = t;
        (self.heard)(&x);
        let now = self.clock(t);
        self.st.rx(&x, now);
        self.st.timer(now);
        while let Some(tx) = self.st.take_tx(self.clock(self.t)) {
            if stop() {
                break;
            }
            self.last = tx.name;
            self.ptt = true;
            on(self.status());
            self.air.transmit_until(self.air.now() + 0.1, &tx.audio, stop);
            self.t = self.air.now();
            self.ptt = false;
            self.st.tx_done(self.clock(self.t));
            on(self.status());
        }
        if stop() {
            self.st.abort(self.clock(self.t));
        }
        let ev = self.st.events();
        for e in &ev {
            if let Event::Frame { snr_db, .. } = e {
                self.snr = Some(*snr_db as f64);
            }
        }
        ev
    }

    fn status(&self) -> Progress {
        Progress::Status { ptt: self.ptt, waiting: self.st.pending(), snr_db: self.snr }
    }

    /// After a contact: the other side may not have heard our goodbye, and we identify.
    fn sign_off(&mut self, on: &mut dyn FnMut(Progress), stop: &dyn Fn() -> bool) {
        // having answered a goodbye, the modem identifies by itself, a little later
        if self.last != "END" {
            self.st.identify(self.clock(self.t));
        }
        let end = self.t + 10.0;
        while self.t < end && !stop() {
            self.step(on, stop);
            if self.last == "IDFrame" {
                break;
            }
        }
    }
}

/// Call a station, exchange Winlink mail and hang up. `stop` ends it at once, also in the middle
/// of a transmission.
pub fn mail(
    air: &mut dyn Air,
    to: &Target,
    x: &mut Exchange,
    on: &mut dyn FnMut(Progress),
    heard: &mut dyn FnMut(&[f64]),
    stop: &dyn Fn() -> bool,
) -> Result<(), String> {
    let bw = Bandwidth::from_hz(to.hz).ok_or(format!("ARDOP has no width of {} Hz", to.hz))?;
    let mut st = Station::new(to.me, to.grid)?;
    st.configure(bw, false, IDLE_S);
    let mut l = Link::new(st, air, heard);
    let from = l.t;
    while l.t < from + LISTEN_S || (to.polite && l.st.channel_busy()) {
        if stop() {
            return Err("stopped".into());
        }
        if l.t > from + BUSY_S {
            return Err("the frequency is in use, so it did not call".into());
        }
        l.step(on, stop);
    }
    l.st.connect(to.them, l.clock(l.t))?;
    on(Progress::Calling);
    let r = contact(&mut l, to.them, x, on, stop);
    if !stop() && l.last != "" {
        l.sign_off(on, stop);
    }
    x.link_lost();
    let mut why = None;
    for e in x.take_events() {
        if let Mail::Failed(e) = &e {
            why = Some(e.clone());
        }
        on(Progress::Mail(e));
    }
    r.and(why.map_or(Ok(()), Err))
}

fn contact(
    l: &mut Link,
    them: &str,
    x: &mut Exchange,
    on: &mut dyn FnMut(Progress),
    stop: &dyn Fn() -> bool,
) -> Result<(), String> {
    let (mut talked, mut over, mut hung_up) = (false, false, false);
    let mut failed = None;
    let mut out: Vec<u8> = Vec::new();
    let mut shown = None;
    loop {
        for e in l.step(on, stop) {
            match e {
                Event::Connected { call, hz } => {
                    talked = true;
                    on(Progress::Connected { call, hz });
                }
                Event::Data(d) => x.receive(&d),
                Event::NoAnswer => return Err(format!("{them} did not answer")),
                Event::Refused(why) => return Err(format!("{them} refused: {why}")),
                Event::Disconnected if !talked => return Err(format!("{them} did not answer")),
                Event::Disconnected => {
                    over = true;
                    x.link_lost();
                }
                _ => {}
            }
        }
        for e in x.take_events() {
            if let Mail::Failed(e) = &e {
                failed.get_or_insert(e.clone());
            }
            on(Progress::Mail(e));
        }
        // a received message that could not be saved must not be confirmed
        if stop() {
            return Err("stopped".into());
        }
        if over {
            return failed.map_or(Ok(()), Err);
        }
        if matches!(l.st.state(), State::Connected { .. }) && !hung_up {
            out.extend(x.take_output());
            let n = l.st.send(&out, l.clock(l.t));
            out.drain(..n);
            if x.finished() && out.is_empty() && l.st.pending() == 0 {
                hung_up = true;
                l.st.disconnect(l.clock(l.t));
            }
        }
        let now = l.status();
        if shown.as_ref() != Some(&now) {
            on(now.clone());
            shown = Some(now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::winlink::{Config, Message};
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex};

    /// Two stations on one frequency, in virtual time: each side's clock waits for the other's.
    struct Wire {
        /// UTC each side has got to; infinite once it has left.
        at: [f64; 2],
        /// What each has sent: (start, audio).
        sent: [VecDeque<(f64, Vec<f64>)>; 2],
    }
    struct End {
        i: usize,
        t: f64,
        w: Arc<(Mutex<Wire>, Condvar)>,
        noise: dispatch_core::channel::Rng,
        /// Seconds this side transmitted.
        aired: f64,
    }
    const T0: f64 = 1_000_000.0;

    fn wire() -> (End, End) {
        let w = Arc::new((
            Mutex::new(Wire { at: [T0; 2], sent: Default::default() }),
            Condvar::new(),
        ));
        let end = |i: usize| End {
            i,
            t: T0,
            w: w.clone(),
            noise: dispatch_core::channel::Rng::new(i as u64 + 1),
            aired: 0.0,
        };
        (end(0), end(1))
    }
    impl End {
        fn reach(&mut self, t: f64) {
            self.t = self.t.max(t);
            self.w.0.lock().unwrap().at[self.i] = self.t;
            self.w.1.notify_all();
        }
    }
    impl Drop for End {
        fn drop(&mut self) {
            if let Ok(mut g) = self.w.0.lock() {
                g.at[self.i] = f64::INFINITY;
            }
            self.w.1.notify_all();
        }
    }
    impl Air for End {
        fn now(&self) -> f64 {
            self.t
        }
        fn capture(&mut self, t0: f64, t1: f64) -> Vec<f64> {
            self.reach(t1);
            let o = 1 - self.i;
            let mut g = self.w.0.lock().unwrap();
            while g.at[o] < t1 - 0.05 {
                g = self.w.1.wait(g).unwrap();
            }
            let n = ((t1 - t0) * FS as f64).round() as usize;
            let mut x: Vec<f64> = (0..n).map(|_| 0.004 * self.noise.normal()).collect();
            for (s, a) in &g.sent[o] {
                let k = ((t0 - s) * FS as f64).round() as i64;
                for (j, v) in x.iter_mut().enumerate() {
                    if let Some(y) = usize::try_from(k + j as i64).ok().and_then(|k| a.get(k)) {
                        *v += 0.1 * y;
                    }
                }
            }
            x
        }
        fn transmit(&mut self, t0: f64, x: &[f64]) {
            self.transmit_until(t0, x, &|| false);
        }
        fn transmit_until(&mut self, t0: f64, x: &[f64], cut: &dyn Fn() -> bool) -> bool {
            let s = t0.max(self.t) + 0.2;
            let mut n = 0;
            self.w.0.lock().unwrap().sent[self.i].push_back((s, vec![]));
            while n < x.len() && !cut() {
                let m = (n + 600).min(x.len());
                let mut g = self.w.0.lock().unwrap();
                g.sent[self.i].back_mut().unwrap().1.extend(&x[n..m]);
                drop(g);
                n = m;
                self.aired += 0.05;
                self.reach(s + n as f64 / FS as f64);
            }
            self.reach(self.t + 0.1);
            n < x.len()
        }
        fn idle_until(&mut self, t: f64) {
            self.reach(t);
        }
    }

    fn exchange(me: &str, them: &str, answering: bool, out: &[Message]) -> Exchange {
        Exchange::new(
            Config {
                call: me.into(),
                them: them.into(),
                grid: "EM73".into(),
                password: None,
                answering,
                largest: 100_000,
                have: Default::default(),
            },
            out,
        )
    }
    fn letter(from: &str, to: &str, n: usize) -> Message {
        let body: String = (0..n).map(|i| format!("Line {i}: {}\n", i * 7919)).collect();
        Message::new(from, vec![to.into()], "Hello", &body, 1_699_999_980.0)
    }
    fn to<'a>(them: &'a str) -> Target<'a> {
        Target { me: "N0AAA", grid: "EM73", them, hz: 500, polite: true }
    }

    /// A station with mail, answering one call; gives what happened in its exchange, and the
    /// callsigns it heard identify.
    fn answer(mut air: End, mail: Vec<Message>) -> std::thread::JoinHandle<(Vec<Mail>, Vec<String>)> {
        std::thread::spawn(move || {
            let mut st = Station::new("N0BBB-10", "FM18").unwrap();
            st.configure(Bandwidth::Hz2000, true, 90);
            let mut x = exchange("N0BBB", "N0AAA", true, &mail);
            let (mut got, mut ids) = (vec![], vec![]);
            let mut none = |_: &[f64]| {};
            let mut l = Link::new(st, &mut air, &mut none);
            let mut end = f64::INFINITY;
            let mut up = false;
            while l.t < end && l.t < T0 + 900.0 {
                for e in l.step(&mut |_| {}, &|| false) {
                    match e {
                        Event::Connected { .. } => up = true,
                        Event::Data(d) => x.receive(&d),
                        Event::Disconnected => end = l.t + 12.0,
                        Event::Id { call, .. } => ids.push(call),
                        _ => {}
                    }
                }
                if up {
                    let d = x.take_output();
                    l.st.send(&d, l.clock(l.t));
                }
                got.extend(x.take_events());
            }
            (got, ids)
        })
    }

    #[test]
    fn mail_goes_both_ways_and_we_sign_off() {
        let (mut a, b) = wire();
        let (up, down) = (letter("N0AAA", "N0BBB", 40), letter("N0BBB", "N0AAA", 25));
        let far = answer(b, vec![down.clone()]);
        let mut x = exchange("N0AAA", "N0BBB-10", false, &[up.clone()]);
        let (mut log, mut rows) = (vec![], 0);
        let r = mail(&mut a, &to("N0BBB-10"), &mut x, &mut |p| log.push(p), &mut |_| rows += 1, &|| false);
        println!("{:.0} s, on the air {:.0} s", a.t - T0, a.aired);
        drop(a);
        let (got, ids) = far.join().unwrap();
        assert_eq!(r, Ok(()));
        assert!(log.contains(&Progress::Connected { call: "N0BBB-10".into(), hz: 500 }));
        assert!(log.contains(&Progress::Mail(Mail::Received(Box::new(down)))));
        assert!(log.contains(&Progress::Mail(Mail::Sent(up.mid.clone()))));
        assert!(got.contains(&Mail::Received(Box::new(up))), "{got:?}");
        assert!(ids.contains(&"N0AAA".to_string()), "we did not identify: {ids:?}");
        assert!(rows > 100);
    }

    #[test]
    fn nobody_there() {
        let (mut a, b) = wire();
        drop(b);
        let mut x = exchange("N0AAA", "N0CCC", false, &[]);
        let r = mail(&mut a, &to("N0CCC"), &mut x, &mut |_| {}, &mut |_| {}, &|| false);
        assert_eq!(r, Err("N0CCC did not answer".into()));
        assert!(a.t - T0 < 90.0 && a.aired < 30.0, "{} {}", a.t - T0, a.aired);
    }

    #[test]
    fn a_busy_frequency_is_left_alone() {
        for polite in [true, false] {
            let (mut a, mut b) = wire();
            // somebody sending tones there for a minute
            let tone: Vec<f64> = (0..60 * FS as usize)
                .map(|i| {
                    let f = 1400.0 + 50.0 * ((i / 600 * 7) % 5) as f64;
                    (std::f64::consts::TAU * f * i as f64 / FS as f64).sin()
                })
                .collect();
            b.transmit(T0, &tone);
            drop(b);
            let mut x = exchange("N0AAA", "N0CCC", false, &[]);
            let t = Target { polite, ..to("N0CCC") };
            let r = mail(&mut a, &t, &mut x, &mut |_| {}, &mut |_| {}, &|| false);
            assert_eq!(a.aired == 0.0, polite, "{r:?}");
            assert_eq!(r.unwrap_err().contains("in use"), polite);
        }
    }

    #[test]
    fn stopping_cuts_the_transmission_and_nothing_follows() {
        let (mut a, b) = wire();
        drop(b);
        let stop = AtomicBool::new(false);
        let mut x = exchange("N0AAA", "N0CCC", false, &[]);
        let mut keyed = 0;
        let mut on = |p| {
            if matches!(p, Progress::Status { ptt: true, .. }) {
                keyed += 1;
                if keyed == 2 {
                    stop.store(true, Ordering::Relaxed);
                }
            }
        };
        let r = mail(&mut a, &to("N0CCC"), &mut x, &mut on, &mut |_| {}, &|| {
            stop.load(Ordering::Relaxed)
        });
        assert_eq!((r, keyed), (Err("stopped".into()), 2));
        assert!(a.aired < 3.0, "only the first call went out: {}", a.aired);
    }

    #[test]
    fn impossible_calls_are_refused() {
        let (mut a, b) = wire();
        drop(b);
        let mut x = exchange("N0AAA", "N0CCC", false, &[]);
        let mut go = |t: Target| mail(&mut a, &t, &mut x, &mut |_| {}, &mut |_| {}, &|| false);
        assert!(go(Target { hz: 700, ..to("N0CCC") }).is_err());
        assert!(go(to("SOMEBODY ELSE")).is_err());
        assert_eq!(a.aired, 0.0);
    }

    /// ardopcf, the reference program, as the radio's other end: its sound goes over a socket in
    /// 20 ms blocks (a build with that in place of its sound card), its own clock keeping time.
    struct Socket {
        s: std::net::TcpStream,
        t: f64,
        rx: Vec<f64>,
        noise: dispatch_core::channel::Rng,
    }
    impl Socket {
        fn block(&mut self, out: &[f64]) {
            use std::io::{Read, Write};
            let mut b = [0u8; 480];
            self.s.read_exact(&mut b).unwrap();
            self.rx.extend(b.chunks(2).map(|c| {
                let v = i16::from_le_bytes([c[0], c[1]]) as f64 / 32768.0;
                0.2 * v + 0.003 * self.noise.normal()
            }));
            for (i, c) in b.chunks_mut(2).enumerate() {
                let v = 0.2 * out.get(i).unwrap_or(&0.0) + 0.003 * self.noise.normal();
                c.copy_from_slice(&((v * 32767.0) as i16).to_le_bytes());
            }
            self.s.write_all(&b).unwrap();
            self.t += 0.02;
        }
    }
    impl Air for Socket {
        fn now(&self) -> f64 {
            self.t
        }
        fn capture(&mut self, t0: f64, t1: f64) -> Vec<f64> {
            self.idle_until(t1);
            let at = |t: f64| ((t - T0) * FS as f64).round() as usize;
            self.rx[at(t0).min(at(t1))..at(t1).min(self.rx.len())].to_vec()
        }
        fn transmit(&mut self, t0: f64, x: &[f64]) {
            self.transmit_until(t0, x, &|| false);
        }
        fn transmit_until(&mut self, t0: f64, x: &[f64], cut: &dyn Fn() -> bool) -> bool {
            self.idle_until(t0 + 0.2);
            for c in x.chunks(240) {
                if cut() {
                    return true;
                }
                self.block(c);
            }
            self.idle_until(self.t + 0.1);
            false
        }
        fn idle_until(&mut self, t: f64) {
            while self.t < t {
                self.block(&[]);
            }
        }
    }

    /// Needs DISPATCH_ARDOPCF="SOUND-PORT HOST-PORT WIDTH" and such an ardopcf about to start.
    #[test]
    #[ignore]
    fn mail_through_real_ardopcf() {
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream};
        use std::time::Duration;
        let v = std::env::var("DISPATCH_ARDOPCF").unwrap();
        let p: Vec<u32> = v.split(' ').map(|p| p.parse().unwrap()).collect();
        let (port, hz) = (p[1], p[2]);
        let s = TcpListener::bind(("127.0.0.1", p[0] as u16)).unwrap().accept().unwrap().0;
        let open = |port: u32| loop {
            match TcpStream::connect(("127.0.0.1", port as u16)) {
                Ok(s) => return s,
                Err(_) => std::thread::sleep(Duration::from_millis(100)),
            }
        };
        let (up, down) = (letter("N0AAA", "N0BBB", 40), letter("N0BBB", "N0AAA", 25));
        let (mut far, want) = (exchange("N0BBB", "N0AAA", true, &[down.clone()]), up.clone());
        let host = std::thread::spawn(move || {
            let (mut ctl, mut data) = (open(port), open(port + 1));
            for c in ["INITIALIZE", "PROTOCOLMODE ARQ", "MYCALL N0BBB-10", "GRIDSQUARE FM18", "ARQBW 2000MAX", "ARQTIMEOUT 60", "LISTEN TRUE"] {
                ctl.write_all(format!("{c}\r").as_bytes()).unwrap();
            }
            ctl.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
            data.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
            let (mut said, mut got, mut b, mut buf) = (vec![], vec![], [0; 4096], vec![]);
            loop {
                match ctl.read(&mut b) {
                    Ok(0) => break,
                    Ok(n) => said.extend(&b[..n]),
                    Err(_) => {}
                }
                match data.read(&mut b) {
                    Ok(0) => break,
                    Ok(n) => buf.extend(&b[..n]),
                    Err(_) => {}
                }
                // length, "ARQ" (or another kind), data
                while buf.len() > 2 && buf.len() >= 2 + (buf[0] as usize * 256 + buf[1] as usize) {
                    let n = 2 + buf[0] as usize * 256 + buf[1] as usize;
                    let f: Vec<u8> = buf.drain(..n).collect();
                    if &f[2..5] == b"ARQ" {
                        far.receive(&f[5..]);
                    }
                }
                got.extend(far.take_events());
                if String::from_utf8_lossy(&said).contains("CONNECTED N0AAA") {
                    let d = far.take_output();
                    if !d.is_empty() {
                        let _ = data.write_all(&(d.len() as u16).to_be_bytes());
                        let _ = data.write_all(&d);
                    }
                }
            }
            (got, String::from_utf8_lossy(&said).into_owned())
        });
        let mut air = Socket { s, t: T0, rx: vec![], noise: dispatch_core::channel::Rng::new(4) };
        air.idle_until(T0 + 3.0);
        let mut x = exchange("N0AAA", "N0BBB-10", false, &[up.clone()]);
        let mut log = vec![];
        let r = mail(&mut air, &Target { hz, ..to("N0BBB-10") }, &mut x, &mut |p| log.push(p), &mut |_| {}, &|| false);
        println!("{:.0} s: {r:?}", air.t - T0);
        air.idle_until(air.t + 6.0);
        drop(air); // ardopcf ends with its sound
        let (got, said) = host.join().unwrap();
        println!("{}", said.replace('\r', " | "));
        assert_eq!(r, Ok(()));
        assert!(log.contains(&Progress::Mail(Mail::Received(Box::new(down)))));
        assert!(log.contains(&Progress::Mail(Mail::Sent(up.mid.clone()))));
        assert!(got.contains(&Mail::Received(Box::new(want))));
    }
}
