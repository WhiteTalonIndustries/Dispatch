// SPDX-License-Identifier: GPL-3.0-or-later AND MIT
//! One Winlink session: the greeting, the login and the messages each way (the B2F protocol).
//!
//! It does no input or output of its own: give it what arrived with [`Exchange::receive`], send
//! what [`Exchange::take_output`] returns, and close the link once [`Exchange::finished`] and all
//! of it is sent. The order of things follows wl2k-go (Copyright (c) 2015 Martin Hebnes Pedersen
//! LA5NTA, MIT; see LICENSE-winlink).

use super::lzhuf;
use super::md5::login_response;
use super::message::{is_mid, Message};
use std::collections::HashSet;

/// Messages offered at a time.
const BLOCK: usize = 5;
/// Bytes to a piece of message.
const PIECE: usize = 125;
/// Longest line, and largest message, that is believed.
const MAX_LINE: usize = 2048;
const MAX_MESSAGE: usize = 16 << 20;

pub struct Config {
    pub call: String,
    /// Who we are connected to, "WL2K" for the Internet servers.
    pub them: String,
    pub grid: String,
    /// The Winlink account's password; the server asks a question only its owner can answer.
    pub password: Option<String>,
    /// We were called, so we greet.
    pub answering: bool,
    /// Largest message to take, compressed bytes; bigger ones stay waiting at the server.
    pub largest: usize,
    /// Numbers of messages already here.
    pub have: HashSet<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The remote program and version.
    Greeting(String),
    /// A line of text from the other side, or what is going on.
    Note(String),
    /// The other side has this message of ours now.
    Sent(String),
    /// It had it already.
    AlreadyThere(String),
    /// It does not want it now; it stays in the outbox.
    Deferred(String),
    Received(Box<Message>),
    /// A waiting message was left at the server: too large.
    TooLarge { mid: String, size: usize },
    Finished,
    Failed(String),
}

struct Offer {
    mid: String,
    title: String,
    size: usize,
    data: Vec<u8>,
    from: usize,
}

struct Wanted {
    mid: String,
    size: usize,
    packed: usize,
}

enum Phase {
    /// The other side's greeting.
    Greeting,
    /// We offered messages.
    Offered,
    /// The other side offers messages, or says it has none.
    Their,
    /// Taking the messages we said yes to.
    Taking,
    Over,
}

pub struct Exchange {
    cfg: Config,
    phase: Phase,
    input: Vec<u8>,
    output: Vec<u8>,
    events: Vec<Event>,
    outbox: Vec<Offer>,
    offered: Vec<Offer>,
    /// Sent, not yet known to have arrived.
    unsure: Vec<String>,
    seen_sid: bool,
    challenge: Option<String>,
    /// Sum of the characters of this block of offers.
    sum: u32,
    wanted: Vec<Wanted>,
    offers: Vec<(char, Option<Wanted>)>,
    /// The other side said it has nothing (more).
    they_have_none: bool,
}

/// A line as text, control codes as spaces.
fn printable(l: &[u8]) -> String {
    l.iter().map(|&b| b as char).map(|c| if c.is_control() { ' ' } else { c }).collect()
}

fn precedence(title: &str) -> u8 {
    ["//WL2K Z/", "//WL2K O/", "//WL2K P/"]
        .iter()
        .position(|p| title.contains(p))
        .unwrap_or(3) as u8
}

impl Exchange {
    pub fn new(cfg: Config, outbox: &[Message]) -> Exchange {
        let mut offers: Vec<Offer> = outbox
            .iter()
            .filter(|m| m.check().is_ok())
            .map(|m| {
                let plain = m.to_bytes();
                Offer {
                    mid: m.mid.clone(),
                    title: m.subject.clone(),
                    size: plain.len(),
                    data: lzhuf::compress(&plain),
                    from: 0,
                }
            })
            .collect();
        offers.sort_by(|a, b| {
            (precedence(&a.title), a.data.len(), &a.mid).cmp(&(precedence(&b.title), b.data.len(), &b.mid))
        });
        let mut x = Exchange {
            cfg,
            phase: Phase::Greeting,
            input: Vec::new(),
            output: Vec::new(),
            events: Vec::new(),
            outbox: offers,
            offered: Vec::new(),
            unsure: Vec::new(),
            seen_sid: false,
            challenge: None,
            sum: 0,
            wanted: Vec::new(),
            offers: Vec::new(),
            they_have_none: false,
        };
        if x.cfg.answering {
            x.greet();
        }
        x
    }

    /// Bytes from the other side.
    pub fn receive(&mut self, data: &[u8]) {
        if self.finished() {
            return;
        }
        self.input.extend(data);
        if let Err(e) = self.run() {
            // tell the other side why, as the protocol has it
            self.line(&format!("*** {e}"));
            self.fail(e);
        }
    }

    /// The link is gone. Not an error if everything was done.
    pub fn link_lost(&mut self) {
        if !self.finished() {
            self.fail("the connection was lost before the exchange was done".into());
        }
    }

    pub fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.output)
    }

    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    /// Nothing more to do but to send the last output and close the link.
    pub fn finished(&self) -> bool {
        matches!(self.phase, Phase::Over)
    }

    /// The message being received: its number, bytes so far and in all.
    pub fn receiving(&self) -> Option<(&str, usize, usize)> {
        let w = self.wanted.first()?;
        matches!(self.phase, Phase::Taking).then(|| (w.mid.as_str(), self.input.len().min(w.packed), w.packed))
    }

    fn fail(&mut self, why: String) {
        self.events.push(Event::Failed(why));
        self.phase = Phase::Over;
    }

    fn line(&mut self, s: &str) {
        self.output.extend(s.bytes().filter(|b| *b != b'\r' && *b != b'\n'));
        self.output.push(b'\r');
    }

    /// The next line that has arrived whole.
    fn next_line(&mut self) -> Result<Option<Vec<u8>>, String> {
        let Some(i) = self.input.iter().position(|&b| b == b'\r') else {
            if self.input.len() > MAX_LINE {
                return Err("line too long".into());
            }
            return Ok(None);
        };
        let l: Vec<u8> = self.input.drain(..=i).collect();
        let l = l.trim_ascii();
        Ok(Some(l.strip_prefix(b"\0").unwrap_or(l).to_vec()))
    }

    fn run(&mut self) -> Result<(), String> {
        loop {
            match self.phase {
                Phase::Over => return Ok(()),
                Phase::Taking => {
                    if !self.take_message()? {
                        return Ok(());
                    }
                }
                _ => {
                    let Some(l) = self.next_line()? else { return Ok(()) };
                    let s = printable(&l);
                    match self.phase {
                        Phase::Greeting => self.greeting(&s, &l)?,
                        Phase::Offered => self.answer(&s)?,
                        _ => self.their_line(&s, &l)?,
                    }
                }
            }
        }
    }

    fn note(&mut self, s: &str) {
        let s = s.trim_start_matches([';', ' ']).trim();
        if !s.is_empty() {
            self.events.push(Event::Note(s.into()));
        }
    }

    fn greet(&mut self) {
        let (call, them, grid) = (self.cfg.call.clone(), self.cfg.them.clone(), self.cfg.grid.clone());
        self.line(&format!(";FW: {call}"));
        self.line(&format!("[Dispatch-{}-B2FHM$]", env!("CARGO_PKG_VERSION")));
        if let (Some(c), Some(p)) = (&self.challenge, &self.cfg.password) {
            let r = login_response(c, p);
            self.line(&format!(";PR: {r}"));
        }
        let prompt = if self.cfg.answering { ">" } else { "" };
        self.line(&format!("; {them} DE {call} ({grid}){prompt}"));
    }

    fn greeting(&mut self, s: &str, raw: &[u8]) -> Result<(), String> {
        if s.starts_with('[') && s.ends_with(']') {
            let sid = &s[1..s.len() - 1];
            let codes = sid.rsplit('-').next().unwrap_or("").to_ascii_uppercase();
            if !codes.contains("B2") {
                return Err("the other side does not know the B2 protocol".into());
            }
            self.seen_sid = true;
            self.events.push(Event::Greeting(sid.into()));
        } else if let Some(c) = s.strip_prefix(";PQ:") {
            self.challenge = Some(c.trim().into());
        } else if self.cfg.answering && s.starts_with('F') {
            if !self.seen_sid {
                return Err("the other side did not say what it is".into());
            }
            self.phase = Phase::Their;
            return self.their_line(s, raw);
        } else if !self.cfg.answering && s.ends_with('>') {
            if !self.seen_sid {
                return Err("the other side is not a Winlink station".into());
            }
            if self.challenge.is_some() && self.cfg.password.is_none() {
                return Err("Winlink asks for your account's password, and none is set".into());
            }
            self.greet();
            self.our_turn();
        } else if !s.starts_with(";FW") {
            self.note(s);
        }
        Ok(())
    }

    fn our_turn(&mut self) {
        if self.outbox.is_empty() {
            if self.they_have_none {
                self.line("FQ");
                self.over();
            } else {
                self.line("FF");
                self.phase = Phase::Their;
            }
            return;
        }
        let n = self.outbox.len().min(BLOCK);
        self.offered = self.outbox.drain(..n).collect();
        let mut sum = 0u32;
        for i in 0..n {
            let o = &self.offered[i];
            let l = format!("FC EM {} {} {} 0", o.mid, o.size, o.data.len());
            sum += l.bytes().map(u32::from).sum::<u32>() + 13;
            self.line(&l);
        }
        self.line(&format!("F> {:02X}", sum.wrapping_neg() & 0xff));
        self.phase = Phase::Offered;
    }

    fn over(&mut self) {
        self.phase = Phase::Over;
        self.events.push(Event::Finished);
    }

    /// An error the other side reports: "*** reason".
    fn remote_error(s: &str) -> Option<String> {
        let t = s.strip_prefix('*')?.trim_matches(['*', ' ']);
        Some(if t.is_empty() { "the other side gave up".into() } else { t.into() })
    }

    /// The answer to our offers: "FS +-=!1234".
    fn answer(&mut self, s: &str) -> Result<(), String> {
        if s.is_empty() || s.starts_with(';') {
            if !s.starts_with(";PM") {
                self.note(s);
            }
            return Ok(());
        }
        if let Some(e) = Self::remote_error(s) {
            return Err(e);
        }
        let mut a = s
            .strip_prefix("FS")
            .ok_or_else(|| format!("unexpected answer: {s}"))?
            .trim()
            .chars()
            .peekable();
        for mut o in std::mem::take(&mut self.offered) {
            match a.next().ok_or("an offered message got no answer")?.to_ascii_uppercase() {
                'Y' | '+' => {}
                'N' | 'R' | '-' => {
                    self.events.push(Event::AlreadyThere(o.mid));
                    continue;
                }
                'L' | 'H' | '=' => {
                    self.events.push(Event::Deferred(o.mid));
                    continue;
                }
                'A' | '!' => {
                    let mut n = String::new();
                    while let Some(d) = a.next_if(char::is_ascii_digit) {
                        n.push(d);
                    }
                    let n: usize = n.parse().map_err(|_| "answer without an offset")?;
                    // more than six digits do not fit the protocol: from the start then
                    o.from = if n > 999_999 { 0 } else { n };
                    if o.from >= o.data.len() {
                        return Err("asked for a part beyond the message's end".into());
                    }
                }
                c => return Err(format!("unknown answer {c}")),
            }
            self.send_message(&o);
            self.unsure.push(o.mid);
        }
        if a.next().is_some() {
            return Err("answers to more messages than were offered".into());
        }
        self.phase = Phase::Their;
        Ok(())
    }

    fn send_message(&mut self, o: &Offer) {
        let title: String = o
            .title
            .chars()
            .map(|c| if (' '..='~').contains(&c) { c } else { '?' })
            .take(80)
            .collect();
        let from = o.from.to_string();
        self.output.extend([1, (title.len() + from.len() + 2) as u8]);
        self.output.extend(title.bytes());
        self.output.push(0);
        self.output.extend(from.bytes());
        self.output.push(0);
        let data = &o.data[o.from..];
        for p in data.chunks(PIECE) {
            self.output.extend([2, p.len() as u8]);
            self.output.extend(p);
        }
        let sum = data.iter().fold(0u8, |s, &b| s.wrapping_add(b));
        self.output.extend([4, sum.wrapping_neg()]);
    }

    fn their_line(&mut self, s: &str, raw: &[u8]) -> Result<(), String> {
        if s.is_empty() {
            return Ok(());
        }
        if let Some(e) = Self::remote_error(s) {
            return Err(e);
        }
        if !s.starts_with(['F', ';']) {
            return Err(format!("unexpected line: {s}"));
        }
        // it goes on, so what we sent has arrived
        for m in std::mem::take(&mut self.unsure) {
            self.events.push(Event::Sent(m));
        }
        if s.starts_with(';') {
            if !s.starts_with(";PM") {
                self.note(s);
            }
            return Ok(());
        }
        match s.get(..2).unwrap_or("") {
            "FA" | "FB" | "FC" | "FD" => {
                self.sum += raw.iter().map(|&b| b as u32).sum::<u32>() + 13;
                if self.offers.len() >= 50 {
                    return Err("too many offers at once".into());
                }
                let offer = if s.starts_with("FC") { Some(Self::offer(s)?) } else { None };
                let sign = match &offer {
                    None => '=',
                    Some(w) if !is_mid(&w.mid) => '=',
                    Some(w) if self.cfg.have.contains(&w.mid) => '-',
                    // twice in one block: the second stays until the first has arrived
                    Some(w) if self.offers.iter().flat_map(|o| &o.1).any(|o| o.mid == w.mid) => '=',
                    Some(w) if w.packed > self.cfg.largest || w.size > MAX_MESSAGE => {
                        self.events.push(Event::TooLarge { mid: w.mid.clone(), size: w.packed });
                        '='
                    }
                    Some(_) => '+',
                };
                self.offers.push((sign, offer));
            }
            "FF" => {
                self.they_have_none = true;
                self.our_turn();
            }
            "FQ" => self.over(),
            "F>" => {
                let sum = std::mem::take(&mut self.sum).wrapping_neg() & 0xff;
                let theirs = s[2..].trim();
                if !theirs.is_empty() && u32::from_str_radix(theirs, 16) != Ok(sum) {
                    return Err("offers damaged (checksum)".into());
                }
                let offers = std::mem::take(&mut self.offers);
                self.they_have_none = offers.is_empty();
                if !offers.is_empty() {
                    let signs: String = offers.iter().map(|o| o.0).collect();
                    self.line(&format!("FS {signs}"));
                }
                self.wanted = offers.into_iter().filter(|o| o.0 == '+').filter_map(|o| o.1).collect();
                if self.wanted.is_empty() {
                    self.our_turn();
                } else {
                    self.phase = Phase::Taking;
                }
            }
            _ => return Err(format!("unknown command: {s}")),
        }
        Ok(())
    }

    /// "FC EM TJKYEIMMHSRB 527 123 0"
    fn offer(s: &str) -> Result<Wanted, String> {
        let bad = || format!("bad offer: {s}");
        let w: Vec<&str> = s.split_whitespace().collect();
        if w.len() < 5 || !["EM", "CM"].contains(&w[1]) {
            return Err(bad());
        }
        Ok(Wanted {
            mid: w[2].into(),
            size: w[3].parse().map_err(|_| bad())?,
            packed: w[4].parse().map_err(|_| bad())?,
        })
    }

    /// Take the next message if all of it has arrived; false if not yet.
    fn take_message(&mut self) -> Result<bool, String> {
        let Some(w) = self.wanted.first() else {
            self.our_turn();
            return Ok(true);
        };
        let d = &self.input;
        let Some(&first) = d.first() else { return Ok(false) };
        if first == b'*' {
            let Some(l) = self.next_line()? else { return Ok(false) };
            let l = printable(&l);
            return Err(Self::remote_error(&l).unwrap_or(l));
        }
        if first != 1 {
            return Err("message does not start as it should".into());
        }
        let Some(&n) = d.get(1) else { return Ok(false) };
        let head = 2 + n as usize;
        if d.len() < head {
            return Ok(false);
        }
        let mut parts = d[2..head].split(|&b| b == 0);
        let (_, from, end) = (parts.next(), parts.next(), parts.next());
        if from != Some(b"0") || end != Some(b"") {
            return Err("message with a bad heading".into());
        }
        let (mut i, mut sum, mut data) = (head, 0u8, Vec::with_capacity(w.packed.min(d.len())));
        loop {
            let (Some(&k), Some(&n)) = (d.get(i), d.get(i + 1)) else {
                // a wrong kind of byte will not get better by waiting
                return match d.get(i) {
                    Some(k) if ![2, 4].contains(k) => Err("message damaged".into()),
                    _ => Ok(false),
                };
            };
            i += 2;
            match k {
                2 => {
                    let n = if n == 0 { 256 } else { n as usize };
                    let Some(p) = d.get(i..i + n) else { return Ok(false) };
                    data.extend(p);
                    sum = p.iter().fold(sum, |s, &b| s.wrapping_add(b));
                    i += n;
                    if data.len() > w.packed {
                        return Err("message longer than offered".into());
                    }
                }
                4 if sum.wrapping_add(n) != 0 => return Err("message damaged (checksum)".into()),
                4 => break,
                _ => return Err("message damaged".into()),
            }
        }
        if data.len() != w.packed {
            return Err("message shorter than offered".into());
        }
        let plain = lzhuf::expand(&data, MAX_MESSAGE)?;
        let m = Message::parse(&plain)?;
        if m.mid != w.mid {
            return Err("not the message that was offered".into());
        }
        self.input.drain(..i);
        self.cfg.have.insert(m.mid.clone());
        self.wanted.remove(0);
        self.events.push(Event::Received(Box::new(m)));
        if self.wanted.is_empty() {
            self.our_turn();
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(call: &str, them: &str, answering: bool) -> Config {
        Config {
            call: call.into(),
            them: them.into(),
            grid: "EM73".into(),
            password: None,
            answering,
            largest: 200_000,
            have: HashSet::new(),
        }
    }

    fn mail(from: &str, to: &str, n: usize) -> Vec<Message> {
        (0..n)
            .map(|i| {
                let mut m = Message::new(from, vec![to.into()], &format!("Test {i}"), &"All well here.\n".repeat(i * 40 + 1), 1_699_999_980.0);
                if i % 3 == 2 {
                    let data = (0..3000u32).map(|x| (x * x >> 3) as u8).collect();
                    m.files.push(super::super::Attachment { name: "a.bin".into(), data });
                }
                m
            })
            .collect()
    }

    /// Both sides against each other, `step` bytes at a time.
    fn talk(a: &mut Exchange, b: &mut Exchange, step: usize) -> (Vec<Event>, Vec<Event>) {
        let (mut ab, mut ba) = (Vec::new(), Vec::new());
        let (mut ea, mut eb) = (Vec::new(), Vec::new());
        loop {
            ab.extend(a.take_output());
            ba.extend(b.take_output());
            ea.extend(a.take_events());
            eb.extend(b.take_events());
            if ab.is_empty() && ba.is_empty() {
                return (ea, eb);
            }
            let n = ab.len().min(step);
            b.receive(&ab.drain(..n).collect::<Vec<_>>());
            let n = ba.len().min(step);
            a.receive(&ba.drain(..n).collect::<Vec<_>>());
        }
    }

    fn got(e: &[Event]) -> Vec<Message> {
        e.iter()
            .filter_map(|e| match e {
                Event::Received(m) => Some((**m).clone()),
                _ => None,
            })
            .collect()
    }
    fn sent(e: &[Event]) -> usize {
        e.iter().filter(|e| matches!(e, Event::Sent(_))).count()
    }

    #[test]
    fn two_stations_exchange_everything() {
        for (n, m, step) in [(0, 0, 7), (1, 0, 1), (0, 1, 1000), (3, 2, 1), (12, 7, 130)] {
            let (x, y) = (mail("N0AAA", "N0BBB", n), mail("N0BBB", "N0AAA", m));
            let mut a = Exchange::new(cfg("N0AAA", "N0BBB", false), &x);
            let mut b = Exchange::new(cfg("N0BBB", "N0AAA", true), &y);
            let (ea, eb) = talk(&mut a, &mut b, step);
            assert!(a.finished() && b.finished());
            assert_eq!(ea.last(), Some(&Event::Finished));
            assert_eq!(eb.last(), Some(&Event::Finished));
            let (mut ga, mut gb) = (got(&ea), got(&eb));
            assert_eq!((sent(&ea), sent(&eb)), (n, m));
            ga.sort_by(|p, q| p.subject.len().cmp(&q.subject.len()).then(p.subject.cmp(&q.subject)));
            gb.sort_by(|p, q| p.subject.len().cmp(&q.subject.len()).then(p.subject.cmp(&q.subject)));
            assert!(ga == y && gb == x);
        }
    }

    fn lines(x: &mut Exchange) -> Vec<String> {
        String::from_utf8_lossy(&x.take_output()).split_terminator('\r').map(String::from).collect()
    }

    #[test]
    fn a_server_with_a_login() {
        let mut c = cfg("LA5NTA", "WL2K", false);
        c.password = Some("FooBar".into());
        let mut x = Exchange::new(c, &[]);
        x.receive(b"[WL2K-2.8.4.8-B2FWIHJM$]\r;PQ: 23753528\r*** MTD Stats Total connects = 2580\r");
        assert!(x.take_output().is_empty());
        x.receive(b"Test CMS >\r");
        let sid = format!("[Dispatch-{}-B2FHM$]", env!("CARGO_PKG_VERSION"));
        assert_eq!(lines(&mut x), [";FW: LA5NTA", &sid, ";PR: 95074758", "; WL2K DE LA5NTA (EM73)", "FF"]);
        x.receive(b"FQ\r");
        assert!(x.finished());
        assert_eq!(x.take_events().last(), Some(&Event::Finished));
    }

    #[test]
    fn a_login_needs_a_password_and_a_refusal_is_told() {
        let mut x = Exchange::new(cfg("N0AAA", "WL2K", false), &[]);
        x.receive(b"[WL2K-5.0-B2FWIHJM$]\r;PQ: 1\rCMS>\r");
        assert!(matches!(x.take_events().last(), Some(Event::Failed(e)) if e.contains("password")));
        let mut x = Exchange::new(cfg("N0AAA", "WL2K", false), &[]);
        x.receive(b"[WL2K-5.0-B2FWIHJM$]\rCMS>\r*** [1] Secure login failed - account password does not match.\r");
        assert!(matches!(x.take_events().last(), Some(Event::Failed(e)) if e.contains("login failed")));
    }

    /// After the greeting, with `n` messages to send.
    fn begun(n: usize) -> (Exchange, Vec<Message>) {
        let m = mail("N0AAA", "W1AW", n);
        let mut x = Exchange::new(cfg("N0AAA", "WL2K", false), &m);
        x.receive(b"[WL2K-5.0-B2FWIHJM$]\rCMS>\r");
        x.take_events();
        (x, m)
    }

    #[test]
    fn every_answer_to_an_offer() {
        let (mut x, m) = begun(4);
        assert_eq!(lines(&mut x).len(), 3 + 4 + 1);
        // the outbox goes smallest first
        x.receive(b"; a comment\rFS N=!100Y\r");
        let out = x.take_output();
        assert_eq!(out[0], 1);
        assert!(out.windows(4).any(|w| w == b"\x00100"));
        let ev = x.take_events();
        assert!(ev.contains(&Event::AlreadyThere(m[0].mid.clone())));
        assert!(ev.iter().any(|e| matches!(e, Event::Deferred(_))));
        assert_eq!(sent(&ev), 0, "not known to have arrived yet");
        x.receive(b"FF\r");
        assert_eq!(sent(&x.take_events()), 2);
        assert_eq!(lines(&mut x), ["FQ"]);
    }

    #[test]
    fn a_lost_link_leaves_messages_unsent() {
        let (mut x, _) = begun(1);
        x.receive(b"FS Y\r");
        x.link_lost();
        let ev = x.take_events();
        assert_eq!(sent(&ev), 0);
        assert!(matches!(ev.last(), Some(Event::Failed(_))));
    }

    #[test]
    fn large_known_and_strange_offers_are_left() {
        let mut c = cfg("N0AAA", "WL2K", false);
        c.have.insert("HAVE1".into());
        c.largest = 1000;
        let mut x = Exchange::new(c, &[]);
        x.receive(b"[WL2K-5.0-B2FWIHJM$]\rCMS>\r");
        x.take_output();
        let l = ["FC EM HAVE1 9 9 0", "FC EM BIG1 9999 1001 0", "FC EM ../../X 9 9 0", "FB P X X X 1 2"];
        let sum: u32 = l.iter().map(|l| l.bytes().map(u32::from).sum::<u32>() + 13).sum();
        x.receive(format!("{}\rF> {:02X}\r", l.join("\r"), sum.wrapping_neg() & 0xff).as_bytes());
        assert_eq!(lines(&mut x), ["FS -===", "FF"]);
        assert!(x.take_events().contains(&Event::TooLarge { mid: "BIG1".into(), size: 1001 }));
        x.receive(b"FC EM A 9 9 0\rF> 00\r");
        assert!(matches!(x.take_events().last(), Some(Event::Failed(_))));
    }

    #[test]
    fn damage_on_the_way_never_passes_as_a_message() {
        let y = mail("N0BBB", "N0AAA", 1);
        let mut b = Exchange::new(cfg("N0BBB", "N0AAA", true), &y);
        let mut a = Exchange::new(cfg("N0AAA", "N0BBB", false), &[]);
        a.receive(&b.take_output());
        b.receive(&a.take_output());
        let offer = b.take_output();
        a.receive(&offer);
        b.receive(&a.take_output());
        let data = b.take_output();
        let hello = b"[X-1-B2FHM$]\r>\r";
        for i in 0..data.len() {
            let mut d = data.clone();
            d[i] ^= 0x24;
            let mut a = Exchange::new(cfg("N0AAA", "N0BBB", false), &[]);
            a.receive(hello);
            a.receive(&offer);
            a.receive(&d);
            a.receive(b"FF\r");
            for m in got(&a.take_events()) {
                // only the title in the heading may differ: it is not used
                assert!(m == y[0] && i < 9, "byte {i}");
            }
        }
    }
}
