// SPDX-License-Identifier: GPL-3.0-or-later
//! Mercury, Rhizomatica's HF modem (github.com/Rhizomatica/mercury), used as a separate program
//! through its VARA-style TCP interface: commands and status lines on one port, the data on the
//! next. Mercury has the sound card and keys the radio itself, so Dispatch must have let go of
//! the radio before a call and takes it back afterwards.
//! Tried with Mercury 1.9.29.

use crate::winlink::{Event, Exchange};
use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

pub const PORT: u16 = 8300;
/// The widths Mercury has, Hz.
pub const WIDTHS: [u32; 3] = [500, 2300, 2750];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Idle,
    Calling,
    Connected,
    /// We hung up; Mercury is still telling the other side.
    Closing,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Modem {
    Connected { call: String, hz: u32 },
    /// The call or the contact is over.
    Disconnected,
    Data(Vec<u8>),
    /// Mercury refused a command.
    Refused(String),
}

/// A connection to a running Mercury.
pub struct Tnc {
    ctl: TcpStream,
    data: TcpStream,
    lines: Vec<u8>,
    /// Data Mercury has not taken yet.
    unsent: VecDeque<u8>,
    /// Commands not yet answered with OK or WRONG.
    asked: VecDeque<String>,
    me: String,
    state: State,
    ptt: bool,
    pending: bool,
    busy: bool,
    snr: Option<f64>,
    buffer: usize,
    /// DISCONNECTED was read: pass it on once the data before it is in.
    ended: Option<Instant>,
}

fn open(host: &str, port: u16) -> std::io::Result<TcpStream> {
    let mut last = std::io::Error::other("no address found");
    for a in (host, port).to_socket_addrs()? {
        match TcpStream::connect_timeout(&a, Duration::from_secs(3)) {
            Ok(s) => {
                s.set_nodelay(true)?;
                s.set_nonblocking(true)?;
                return Ok(s);
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn lost(e: impl std::fmt::Display) -> String {
    format!("the connection to Mercury was lost: {e}")
}

/// What is waiting on a socket; an error once the other side has closed it.
fn read(s: &mut TcpStream) -> Result<Vec<u8>, String> {
    let (mut out, mut buf) = (Vec::new(), [0; 4096]);
    loop {
        match s.read(&mut buf) {
            Ok(0) if out.is_empty() => return Err(lost("closed (is another program using it?)")),
            Ok(0) => return Ok(out),
            Ok(n) => out.extend(&buf[..n]),
            Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(out),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(lost(e)),
        }
    }
}

impl Tnc {
    /// Connect to the Mercury at `at` ("host" or "host:port") as station `me`.
    pub fn open(at: &str, me: &str) -> Result<Tnc, String> {
        let at = at.trim();
        let (host, port) = match at.rsplit_once(':') {
            Some((h, p)) => (h, p.parse().map_err(|_| format!("not a port: {p}"))?),
            None => (at, PORT),
        };
        let host = if host.is_empty() { "127.0.0.1" } else { host };
        let next = port.checked_add(1).ok_or("not a port: 65535")?;
        let e = |e| format!("Mercury does not answer at {host} port {port} ({e}); is it running?");
        let mut t = Tnc {
            ctl: open(host, port).map_err(e)?,
            data: open(host, next).map_err(e)?,
            lines: Vec::new(),
            unsent: VecDeque::new(),
            asked: VecDeque::new(),
            me: me.to_ascii_uppercase(),
            state: State::Idle,
            ptt: false,
            pending: false,
            busy: false,
            snr: None,
            buffer: 0,
            ended: None,
        };
        t.command(&format!("MYCALL {}", t.me.clone()))?;
        // Mercury's own station ID before a call and after a contact
        t.command("CWID ON")?;
        // Winlink's messages are compressed already
        t.command("COMPRESSION OFF")?;
        Ok(t)
    }

    fn command(&mut self, c: &str) -> Result<(), String> {
        let line = format!("{c}\r");
        let (mut b, start) = (line.as_bytes(), Instant::now());
        while !b.is_empty() {
            match self.ctl.write(b) {
                Ok(n) => b = &b[n..],
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                    if start.elapsed() > Duration::from_secs(3) {
                        return Err("Mercury takes no commands; is it stuck?".into());
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(e) => return Err(lost(e)),
            }
        }
        self.asked.push_back(c.into());
        Ok(())
    }

    /// Call `them`, `hz` wide.
    pub fn call(&mut self, them: &str, hz: u32) -> Result<(), String> {
        if self.state != State::Idle {
            return Err("Mercury already has a contact".into());
        }
        if !WIDTHS.contains(&hz) {
            return Err(format!("Mercury has no width of {hz} Hz"));
        }
        self.command(&format!("BW{hz}"))?;
        self.command(&format!("CONNECT {} {}", self.me, them.to_ascii_uppercase()))?;
        self.state = State::Calling;
        self.ended = None;
        Ok(())
    }

    pub fn listen(&mut self, on: bool) -> Result<(), String> {
        self.command(if on { "LISTEN ON" } else { "LISTEN OFF" })
    }

    pub fn send(&mut self, d: &[u8]) {
        self.unsent.extend(d);
    }

    /// Hang up once everything sent has arrived.
    pub fn hang_up(&mut self) -> Result<(), String> {
        self.state = State::Closing;
        self.command("DISCONNECT")
    }

    /// End the call or contact at once: Mercury stops sending, then sends one short frame to tell
    /// the other station.
    pub fn abort(&mut self) -> Result<(), String> {
        self.unsent.clear();
        self.state = State::Closing;
        self.command("ABORT")
    }

    pub fn state(&self) -> State {
        self.state
    }
    /// Mercury is transmitting.
    pub fn ptt(&self) -> bool {
        self.ptt
    }
    /// Mercury has more to do on the air: transmitting, or about to.
    pub fn on_air(&self) -> bool {
        self.ptt || self.pending || self.state != State::Idle
    }
    pub fn busy(&self) -> bool {
        self.busy
    }
    pub fn snr_db(&self) -> Option<f64> {
        self.snr
    }
    /// Bytes not yet confirmed by the other station.
    pub fn waiting(&self) -> usize {
        self.unsent.len() + self.buffer
    }

    /// Pass on what is waiting to be sent, and return what has happened.
    pub fn poll(&mut self) -> Result<Vec<Modem>, String> {
        let mut out = Vec::new();
        while !self.unsent.is_empty() && self.state != State::Calling {
            match self.data.write(self.unsent.as_slices().0) {
                Ok(n) => {
                    self.unsent.drain(..n);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(lost(e)),
            }
        }
        let got = read(&mut self.ctl)?;
        self.lines.extend(got);
        while let Some(i) = self.lines.iter().position(|&b| b == b'\r' || b == b'\n') {
            let l: Vec<u8> = self.lines.drain(..=i).collect();
            self.line(String::from_utf8_lossy(&l).trim(), &mut out);
        }
        if self.lines.len() > 4096 {
            return Err("what answers there is not Mercury".into());
        }
        let d = read(&mut self.data)?;
        if !d.is_empty() {
            out.push(Modem::Data(d));
        }
        // the last data may come a moment after the word that the contact has ended
        if self.ended.is_some_and(|t| t.elapsed() > Duration::from_millis(400)) {
            self.ended = None;
            self.state = State::Idle;
            self.unsent.clear();
            out.push(Modem::Disconnected);
        }
        Ok(out)
    }

    fn line(&mut self, l: &str, out: &mut Vec<Modem>) {
        let w: Vec<&str> = l.split_whitespace().collect();
        match w[..] {
            ["OK"] => {
                self.asked.pop_front();
            }
            ["WRONG"] => {
                let c = self.asked.pop_front().unwrap_or_default();
                if c.starts_with("CONNECT") {
                    self.state = State::Idle;
                }
                out.push(Modem::Refused(c));
            }
            ["CONNECTED", from, to, hz, ..] => {
                let call = if from.eq_ignore_ascii_case(&self.me) { to } else { from };
                self.pending = false;
                self.ended = None;
                // hung up just before it answered: the contact is ending already
                if self.state != State::Closing {
                    self.state = State::Connected;
                    out.push(Modem::Connected {
                        call: call.into(),
                        hz: hz.parse().unwrap_or(0),
                    });
                }
            }
            ["DISCONNECTED"] => {
                if self.state != State::Idle {
                    self.ended = Some(Instant::now());
                }
            }
            ["PTT", s] => self.ptt = s == "ON",
            ["BUSY", s] => self.busy = s == "ON",
            ["PENDING"] => self.pending = true,
            ["CANCELPENDING"] => self.pending = false,
            ["BUFFER", n] => self.buffer = n.parse().unwrap_or(self.buffer),
            ["SN", v] => self.snr = v.parse().ok().or(self.snr),
            _ => {}
        }
    }
}

/// What a Winlink call through Mercury reports as it goes.
#[derive(Clone, Debug, PartialEq)]
pub enum Progress {
    Mail(Event),
    Calling,
    Connected { call: String, hz: u32 },
    /// Keyed, bytes still to be confirmed, and the signal-to-noise ratio.
    Status { ptt: bool, waiting: usize, snr_db: Option<f64> },
}

/// Call `them` through the Mercury at `at`, exchange Winlink mail and hang up. Returns once
/// Mercury is off the air, so that the radio can be taken back. `stop` ends it early.
pub fn mail(
    at: &str,
    me: &str,
    them: &str,
    hz: u32,
    x: &mut Exchange,
    on: &mut dyn FnMut(Progress),
    stop: &dyn Fn() -> bool,
) -> Result<(), String> {
    let mut t = Tnc::open(at, me)?;
    let r = contact(&mut t, them, hz, x, on, stop);
    if r.is_err() && t.state != State::Idle {
        let _ = t.abort();
    }
    // Mercury tells the other station it is over: at most a minute or so
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(75) && t.poll().is_ok() {
        // a moment without anything pending, since PENDING follows DISCONNECTED
        if !t.on_air() && start.elapsed() > Duration::from_millis(500) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    x.link_lost();
    let mut why = None;
    for e in x.take_events() {
        if let Event::Failed(e) = &e {
            why = Some(e.clone());
        }
        on(Progress::Mail(e));
    }
    r.and(why.map_or(Ok(()), Err))
}

fn contact(
    t: &mut Tnc,
    them: &str,
    hz: u32,
    x: &mut Exchange,
    on: &mut dyn FnMut(Progress),
    stop: &dyn Fn() -> bool,
) -> Result<(), String> {
    t.call(them, hz)?;
    on(Progress::Calling);
    let mut last = None;
    let mut talked = false;
    let mut failed = None;
    loop {
        for e in t.poll()? {
            match e {
                Modem::Connected { call, hz } => {
                    talked = true;
                    on(Progress::Connected { call, hz });
                }
                Modem::Data(d) => x.receive(&d),
                Modem::Refused(c) if c.starts_with("CONNECT") || c.starts_with("MYCALL") => {
                    return Err(format!("Mercury refused \"{c}\""));
                }
                Modem::Refused(_) => {}
                Modem::Disconnected if !talked => return Err(format!("{them} did not answer")),
                Modem::Disconnected => {
                    x.link_lost();
                    for e in x.take_events() {
                        if let Event::Failed(e) = &e {
                            failed.get_or_insert(e.clone());
                        }
                        on(Progress::Mail(e));
                    }
                    return failed.map_or(Ok(()), Err);
                }
            }
        }
        for e in x.take_events() {
            if let Event::Failed(e) = &e {
                failed = Some(e.clone());
            }
            on(Progress::Mail(e));
        }
        // a received message that could not be saved must not be confirmed
        if stop() {
            return Err("stopped".into());
        }
        if t.state == State::Connected {
            let d = x.take_output();
            t.send(&d);
            if x.finished() && t.unsent.is_empty() {
                t.hang_up()?;
            }
        }
        let now = Progress::Status { ptt: t.ptt, waiting: t.waiting(), snr_db: t.snr };
        if last.as_ref() != Some(&now) {
            on(now.clone());
            last = Some(now);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::winlink::{Config, Message};
    use std::net::TcpListener;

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
        Message::new(from, vec![to.into()], "Hello", &"All well.\n".repeat(n), 1_699_999_980.0)
    }

    /// Listeners on two ports in a row, as Mercury has them.
    fn ports() -> (TcpListener, TcpListener, String) {
        loop {
            let a = TcpListener::bind("127.0.0.1:0").unwrap();
            let p = a.local_addr().unwrap().port();
            if let Some(b) = p.checked_add(1).and_then(|p| TcpListener::bind(("127.0.0.1", p)).ok()) {
                return (a, b, format!("127.0.0.1:{p}"));
            }
        }
    }

    /// A stand-in Mercury with a Winlink station behind it; `answers` or not. Returns the
    /// commands it was given and what its station heard.
    fn fake(
        l: (TcpListener, TcpListener),
        answers: bool,
        mail: Vec<Message>,
    ) -> std::thread::JoinHandle<(Vec<String>, Vec<Event>)> {
        std::thread::spawn(move || {
            let (mut c, mut d) = (l.0.accept().unwrap().0, l.1.accept().unwrap().0);
            c.set_nonblocking(true).unwrap();
            d.set_nonblocking(true).unwrap();
            let (mut asked, mut heard, mut lines) = (Vec::new(), Vec::new(), Vec::new());
            let mut x: Option<Exchange> = None;
            while let Ok(b) = read(&mut c) {
                lines.extend(b);
                while let Some(i) = lines.iter().position(|&b| b == b'\r') {
                    let s = String::from_utf8(lines.drain(..=i).collect::<Vec<u8>>()).unwrap();
                    let s = s.trim().to_string();
                    c.write_all(b"OK\r").unwrap();
                    if s.starts_with("CONNECT") {
                        c.write_all(b"BITRATE (16) 58 BPS\rPTT ON\rPTT OFF\r").unwrap();
                        if answers {
                            c.write_all(b"CONNECTED N0AAA N0BBB 500\rSN 8.2\r").unwrap();
                            x = Some(exchange("N0BBB", "N0AAA", true, &mail));
                        } else {
                            c.write_all(b"DISCONNECTED\r").unwrap();
                        }
                    }
                    if s == "DISCONNECT" || s == "ABORT" {
                        c.write_all(b"DISCONNECTED\rPENDING\rPTT ON\r").unwrap();
                        std::thread::sleep(Duration::from_millis(700));
                        c.write_all(b"PTT OFF\rCANCELPENDING\r").unwrap();
                    }
                    asked.push(s);
                }
                if let Some(x) = &mut x {
                    if let Ok(b) = read(&mut d) {
                        x.receive(&b);
                    }
                    d.write_all(&x.take_output()).unwrap();
                    heard.extend(x.take_events());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            (asked, heard)
        })
    }

    #[test]
    fn mail_both_ways_and_the_radio_is_free_afterwards() {
        let (a, b, at) = ports();
        let (up, down) = (letter("N0AAA", "N0BBB", 90), letter("N0BBB", "N0AAA", 5));
        let m = fake((a, b), true, vec![down.clone()]);
        let mut x = exchange("N0AAA", "N0BBB", false, std::slice::from_ref(&up));
        let (mut ev, start) = (Vec::new(), Instant::now());
        mail(&at, "n0aaa", "n0bbb", 500, &mut x, &mut |p| ev.push(p), &|| false).unwrap();
        assert!(start.elapsed() > Duration::from_millis(700), "waits for Mercury to unkey");
        assert!(ev.contains(&Progress::Connected { call: "N0BBB".into(), hz: 500 }));
        assert!(ev.contains(&Progress::Mail(Event::Sent(up.mid.clone()))));
        assert!(ev.contains(&Progress::Mail(Event::Received(Box::new(down)))));
        assert!(ev.iter().any(|p| matches!(p, Progress::Status { snr_db: Some(s), .. } if *s == 8.2)));
        let (asked, heard) = m.join().unwrap();
        assert_eq!(
            asked,
            ["MYCALL N0AAA", "CWID ON", "COMPRESSION OFF", "BW500", "CONNECT N0AAA N0BBB", "DISCONNECT"]
        );
        assert!(heard.contains(&Event::Received(Box::new(up))));
    }

    #[test]
    fn no_answer_and_a_stop() {
        let (a, b, at) = ports();
        let m = fake((a, b), false, vec![]);
        let mut x = exchange("N0AAA", "N0BBB", false, &[]);
        let e = mail(&at, "N0AAA", "N0BBB", 2300, &mut x, &mut |_| {}, &|| false).unwrap_err();
        assert!(e.contains("did not answer"));
        assert!(!m.join().unwrap().0.contains(&"ABORT".into()));

        let (a, b, at) = ports();
        let m = fake((a, b), true, vec![]);
        let mut x = exchange("N0AAA", "N0BBB", false, &[]);
        assert!(mail(&at, "N0AAA", "N0BBB", 2300, &mut x, &mut |_| {}, &|| true).is_err());
        assert_eq!(m.join().unwrap().0.last().unwrap(), "ABORT");
    }

    #[test]
    fn no_mercury_there() {
        let (a, b, at) = ports();
        drop((a, b));
        let e = Tnc::open(&at, "N0AAA").err().unwrap();
        assert!(e.contains("is it running"), "{e}");
        assert!(Tnc::open("localhost:x", "N0AAA").is_err());
    }

    /// Two real Mercury programs whose sound is joined: DISPATCH_MERCURY="host:port host:port".
    #[test]
    fn mail_through_real_mercury() {
        let Ok(v) = std::env::var("DISPATCH_MERCURY") else { return };
        let (a, b) = v.split_once(' ').unwrap();
        let (up, down) = (letter("N0AAA", "N0BBB", 300), letter("N0BBB", "N0AAA", 100));
        let (sent, want) = (up.clone(), down.clone());
        let (b, done) = (b.to_string(), std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)));
        let fin = done.clone();
        let other = std::thread::spawn(move || {
            let mut t = Tnc::open(&b, "N0BBB").unwrap();
            t.listen(true).unwrap();
            let mut x = exchange("N0BBB", "N0AAA", true, &[down]);
            let mut ev = Vec::new();
            while !fin.load(std::sync::atomic::Ordering::Relaxed) {
                for e in t.poll().unwrap() {
                    if let Modem::Data(d) = e {
                        x.receive(&d);
                    }
                }
                if t.state() == State::Connected {
                    let d = x.take_output();
                    t.send(&d);
                }
                ev.extend(x.take_events());
                std::thread::sleep(Duration::from_millis(20));
            }
            ev
        });
        std::thread::sleep(Duration::from_millis(500));
        let mut x = exchange("N0AAA", "N0BBB", false, &[up]);
        let start = Instant::now();
        let mut ev = Vec::new();
        let r = mail(
            a,
            "N0AAA",
            "N0BBB",
            2300,
            &mut x,
            &mut |p| {
                eprintln!("{:6.1} {p:?}", start.elapsed().as_secs_f64());
                ev.push(p);
            },
            &|| start.elapsed() > Duration::from_secs(400),
        );
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        let theirs = other.join().unwrap();
        r.unwrap();
        assert!(ev.contains(&Progress::Mail(Event::Received(Box::new(want)))));
        assert!(theirs.contains(&Event::Received(Box::new(sent))));
    }
}
