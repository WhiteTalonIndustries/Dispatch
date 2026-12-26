// SPDX-License-Identifier: GPL-3.0-or-later
//! Winlink over the Internet: the common message servers, by TCP ("Telnet").
//! The login's password here is a fixed one for every program; the account's own password is
//! never sent (see [`super::md5::login_response`]). Messages travel unencrypted, as on the air.

use super::exchange::{Event, Exchange};
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

pub const SERVER: &str = "server.winlink.org:8772";
/// Where Winlink wants programs it hasn't approved yet: the servers above refuse them.
pub const TEST_SERVER: &str = "cms-z.winlink.org:8772";
const PASSWORD: &str = "CMSTelnet";
/// Silence after which the other side is taken for gone.
const QUIET: Duration = Duration::from_secs(120);

/// Connect to `server`, log in as `call` and run the exchange; `on` gets every event as it
/// happens and `stop` ends it early. Nothing is sent between an event and the next look at
/// `stop`, so a message that could not be saved is not confirmed.
pub fn run(
    server: &str,
    call: &str,
    x: &mut Exchange,
    on: &mut dyn FnMut(Event),
    stop: &dyn Fn() -> bool,
) -> Result<(), String> {
    let r = connect(server).and_then(|s| session(s, call, x, on, stop));
    x.link_lost();
    let mut failed = None;
    for e in x.take_events() {
        if let Event::Failed(why) = &e {
            failed = Some(why.clone());
        }
        on(e);
    }
    r.and(failed.map_or(Ok(()), Err))
}

fn connect(server: &str) -> Result<TcpStream, String> {
    let mut why = "no address found".to_string();
    for a in server.to_socket_addrs().map_err(|e| format!("{server}: {e}"))? {
        match TcpStream::connect_timeout(&a, Duration::from_secs(15)) {
            Ok(s) => return Ok(s),
            Err(e) => why = e.to_string(),
        }
    }
    Err(format!("{server}: {why}"))
}

fn session(
    mut s: TcpStream,
    call: &str,
    x: &mut Exchange,
    on: &mut dyn FnMut(Event),
    stop: &dyn Fn() -> bool,
) -> Result<(), String> {
    let err = |e: std::io::Error| format!("connection to Winlink: {e}");
    s.set_read_timeout(Some(Duration::from_millis(200))).map_err(err)?;
    s.set_write_timeout(Some(Duration::from_secs(60))).map_err(err)?;
    let mut last = Instant::now();
    let mut login: Option<Vec<u8>> = Some(Vec::new());
    let mut buf = [0; 4096];
    loop {
        // events first: a received message is saved before the server hears that it arrived
        let mut lost = None;
        for e in x.take_events() {
            if let Event::Failed(why) = &e {
                lost = Some(why.clone());
            }
            on(e);
        }
        if stop() {
            return Err("stopped".into());
        }
        let out = x.take_output();
        if login.is_none() && !out.is_empty() {
            s.write_all(&out).map_err(err)?;
            last = Instant::now();
        }
        if x.finished() {
            return lost.map_or(Ok(()), Err);
        }
        let n = match s.read(&mut buf) {
            Ok(0) => return Err("Winlink closed the connection".into()),
            Ok(n) => n,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {
                if last.elapsed() > QUIET {
                    return Err("no answer from Winlink".into());
                }
                continue;
            }
            Err(e) => return Err(err(e)),
        };
        last = Instant::now();
        let Some(l) = &mut login else {
            x.receive(&buf[..n]);
            continue;
        };
        // "Callsign :" and "Password :", each to be answered; the rest is the exchange's
        l.extend(&buf[..n]);
        while let Some(i) = l.iter().position(|&b| b == b'\r') {
            let line: Vec<u8> = l.drain(..=i).collect();
            let line = String::from_utf8_lossy(&line).trim().to_ascii_lowercase();
            if line.starts_with("callsign") {
                s.write_all(format!("{call}\r").as_bytes()).map_err(err)?;
            } else if line.starts_with("password") {
                s.write_all(format!("{PASSWORD}\r").as_bytes()).map_err(err)?;
                let rest = std::mem::take(l);
                login = None;
                x.receive(&rest);
                break;
            }
        }
        if login.as_ref().is_some_and(|l| l.len() > 4096) {
            return Err("not a Winlink server".into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Config, Message};
    use super::*;
    use std::net::TcpListener;

    fn cfg(call: &str, answering: bool) -> Config {
        Config {
            call: call.into(),
            them: "WL2K".into(),
            grid: "EM73".into(),
            password: None,
            answering,
            largest: 100_000,
            have: Default::default(),
        }
    }

    fn line(s: &mut TcpStream) -> String {
        let (mut l, mut b) = (Vec::new(), [0]);
        while s.read(&mut b).unwrap() == 1 && b[0] != b'\r' {
            l.push(b[0]);
        }
        String::from_utf8(l).unwrap()
    }

    #[test]
    fn a_whole_visit_to_a_server() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = l.local_addr().unwrap().to_string();
        let mail = |f: &str, t: &str| Message::new(f, vec![t.into()], "Hi", &"Text\n".repeat(900), 1.7e9);
        let (up, down) = (mail("N0AAA", "W1AW"), mail("W1AW", "N0AAA"));
        let theirs = down.clone();
        let server = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            s.write_all(b"Callsign :\r").unwrap();
            assert_eq!(line(&mut s), "N0AAA");
            s.write_all(b"Password :\r").unwrap();
            assert_eq!(line(&mut s), "CMSTelnet");
            let mut x = Exchange::new(cfg("WL2K", true), &[theirs]);
            let mut buf = [0; 1000];
            let mut got = Vec::new();
            loop {
                s.write_all(&x.take_output()).unwrap();
                got.extend(x.take_events());
                match s.read(&mut buf) {
                    Ok(n) if n > 0 && !x.finished() => x.receive(&buf[..n]),
                    _ => return got,
                }
            }
        });
        let mut x = Exchange::new(cfg("N0AAA", false), std::slice::from_ref(&up));
        let mut ev = Vec::new();
        run(&at, "N0AAA", &mut x, &mut |e| ev.push(e), &|| false).unwrap();
        assert!(ev.contains(&Event::Sent(up.mid.clone())));
        assert!(ev.iter().any(|e| matches!(e, Event::Received(m) if m.body == down.body)));
        assert!(server.join().unwrap().iter().any(|e| matches!(e, Event::Received(m) if m.body == up.body)));
    }

    #[test]
    fn a_dropped_connection_and_a_stop_are_errors() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = l.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            drop(l.accept());
            let _open = l.accept();
            std::thread::sleep(Duration::from_secs(5));
        });
        for stop in [false, true] {
            let mut x = Exchange::new(cfg("N0AAA", false), &[]);
            assert!(run(&at, "N0AAA", &mut x, &mut |_| {}, &|| stop).is_err());
        }
    }
}
