// SPDX-License-Identifier: GPL-3.0-or-later
//! The Winlink client as the windows use it: the mailbox, the account's password, and one
//! connection at a time running in the background.

use super::exchange::{self, Event, Exchange};
use super::mailbox::{Folder, Mailbox};
use super::message::{address, Message};
use super::telnet;
use crate::ardop;
use crate::mercury::{self, Progress};
use crate::op::Meter;
use crate::session::Opener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;

/// What a refusal of the program itself means.
const NOT_APPROVED: &str = "Winlink hasn't approved Dispatch for its real servers yet. Nothing is \
                            wrong with your account or password. Only the test server takes it";

/// How to reach the other side.
#[derive(Clone, Debug, PartialEq)]
pub enum Via {
    /// Winlink's servers, by TCP; "host:port".
    Internet { server: String },
    /// A gateway or station on the air, through a running Mercury at "host:port".
    Mercury { at: String, hz: u32 },
    /// The same by ARDOP, on Dispatch's own radio. `polite`: only if the frequency is clear.
    Ardop { hz: u32, polite: bool },
}

impl Via {
    pub fn by_radio(&self) -> bool {
        !matches!(self, Via::Internet { .. })
    }
}

/// One connection to make.
#[derive(Clone, Debug)]
pub struct Call {
    pub via: Via,
    pub me: String,
    pub grid: String,
    /// The gateway or station to call (not used for the Internet).
    pub them: String,
    /// Another station rather than a gateway: only messages for it alone are offered.
    pub direct: bool,
    /// Largest message to take, compressed bytes.
    pub largest: usize,
}

enum Report {
    Mail(Event),
    Calling,
    Connected { call: String, hz: u32 },
    Status { ptt: bool, waiting: usize, snr_db: Option<f64> },
    Row(Vec<f32>, f64),
    Over(Result<(), String>),
}

struct Job {
    call: Call,
    stop: Arc<AtomicBool>,
    rx: mpsc::Receiver<Report>,
    thread: Option<JoinHandle<()>>,
}

pub struct Client {
    dir: PathBuf,
    pub mailbox: Mailbox,
    password: Option<String>,
    job: Option<Job>,
    /// The last thing that happened, for the status line.
    pub status: String,
    /// What happened in this and earlier connections.
    pub log: Vec<String>,
    /// Transmitting (through Mercury or ARDOP).
    pub ptt: bool,
    /// ARDOP: new waterfall rows, drained by the session, and the receive level.
    pub rows: Vec<Vec<f32>>,
    pub level_dbfs: f64,
}

/// What [`Client::poll`] has to tell.
#[derive(Default, Debug, PartialEq)]
pub struct News {
    /// Lines for the log.
    pub notes: Vec<String>,
    /// Messages received since the last look.
    pub received: usize,
    /// The connection is over, and the radio free.
    pub over: bool,
}

fn write_private(p: &Path, s: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    let mut f = o.open(p)?;
    #[cfg(unix)]
    {
        // also if the file was there already
        use std::os::unix::fs::PermissionsExt;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    f.write_all(s.as_bytes())
}

impl Client {
    /// The client whose mail is kept in `dir`.
    pub fn open(dir: &Path) -> Client {
        let password = std::fs::read_to_string(dir.join("password"))
            .ok()
            .map(|p| p.trim_end_matches(['\r', '\n']).to_string())
            .filter(|p| !p.is_empty());
        Client {
            dir: dir.into(),
            mailbox: Mailbox::open(dir),
            password,
            job: None,
            status: String::new(),
            log: Vec::new(),
            ptt: false,
            rows: Vec::new(),
            level_dbfs: -120.0,
        }
    }

    pub fn has_password(&self) -> bool {
        self.password.is_some()
    }

    /// Use `password` for the account; `keep` saves it in a file only this user can read,
    /// otherwise it is forgotten when Dispatch closes. An empty one removes it.
    pub fn set_password(&mut self, password: &str, keep: bool) -> Result<(), String> {
        let file = self.dir.join("password");
        self.password = (!password.is_empty()).then(|| password.to_string());
        if keep && !password.is_empty() {
            return std::fs::create_dir_all(&self.dir)
                .and_then(|_| write_private(&file, password))
                .map_err(|e| format!("the password was not saved: {e}"));
        }
        match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(format!("the saved password was not removed: {e}"))
            }
            _ => Ok(()),
        }
    }

    pub fn running(&self) -> bool {
        self.job.is_some()
    }

    /// The connection going on uses the radio.
    pub fn on_radio(&self) -> bool {
        self.modem().is_some()
    }

    /// What has the radio: "Mercury" or "ARDOP".
    pub fn modem(&self) -> Option<&'static str> {
        match self.job.as_ref()?.call.via {
            Via::Internet { .. } => None,
            Via::Mercury { .. } => Some("Mercury"),
            Via::Ardop { .. } => Some("ARDOP"),
        }
    }

    /// The messages `call` would offer.
    pub fn offers(&self, call: &Call) -> Vec<Message> {
        let mut m = self.mailbox.outbox();
        if call.direct {
            let them = address(&call.them).unwrap_or_default();
            m.retain(|m| m.cc.is_empty() && m.to == [them.clone()]);
        }
        m
    }

    /// Check that `call` can be made, without making it.
    pub fn check(&self, call: &Call) -> Result<(), String> {
        if self.job.is_some() {
            return Err("a Winlink connection is already going".into());
        }
        if !crate::op::is_call(call.me.split('-').next().unwrap_or("")) {
            return Err("set your callsign first (Radio panel)".into());
        }
        if call.via.by_radio() {
            let them = address(&call.them)?;
            if them.starts_with("SMTP:") || !crate::op::is_call(them.split('-').next().unwrap_or("")) {
                return Err(format!("not a station to call: {}", call.them));
            }
        }
        if self.password.is_none() && !call.direct {
            return Err("enter your Winlink password first".into());
        }
        Ok(())
    }

    /// Make the connection in the background. The radio must already be free; `open` gives it to
    /// ARDOP, and nothing else uses that.
    pub fn start(&mut self, call: Call, open: Option<Opener>) -> Result<(), String> {
        self.check(&call)?;
        if open.is_none() && matches!(call.via, Via::Ardop { .. }) {
            return Err("there is no radio to use".into());
        }
        let them = if call.via.by_radio() {
            call.them.trim().to_ascii_uppercase()
        } else {
            "WL2K".to_string()
        };
        let cfg = exchange::Config {
            call: call.me.to_ascii_uppercase(),
            them: them.clone(),
            grid: call.grid.clone(),
            password: self.password.clone().filter(|_| !call.direct),
            answering: false,
            largest: call.largest,
            have: self.mailbox.received(),
        };
        let mut x = Exchange::new(cfg, &self.offers(&call));
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let (st, c, dir) = (stop.clone(), call.clone(), self.dir.clone());
        let thread = std::thread::spawn(move || {
            let mut bx = Mailbox::open(&dir);
            let mut trouble = None;
            // on disk before the other side hears that it arrived
            let mut save = |e: &Event| {
                let r = match e {
                    Event::Received(m) => bx.add(Folder::In, (**m).clone()),
                    Event::Sent(m) | Event::AlreadyThere(m) => bx.move_to(Folder::Out, m, Folder::Sent),
                    _ => Ok(()),
                };
                if let Err(e) = r {
                    trouble = Some(format!("can't save a message in {}: {e}", dir.display()));
                    st.store(true, Ordering::Relaxed);
                }
            };
            let stopped = || st.load(Ordering::Relaxed);
            let mut progress = |p| {
                let _ = tx.send(match p {
                    Progress::Mail(e) => {
                        save(&e);
                        Report::Mail(e)
                    }
                    Progress::Calling => Report::Calling,
                    Progress::Connected { call, hz } => Report::Connected { call, hz },
                    Progress::Status { ptt, waiting, snr_db } => Report::Status { ptt, waiting, snr_db },
                });
            };
            let r = match &c.via {
                Via::Internet { server } => {
                    let _ = tx.send(Report::Calling);
                    telnet::run(
                        server,
                        &c.me.to_ascii_uppercase(),
                        &mut x,
                        &mut |e| progress(Progress::Mail(e)),
                        &stopped,
                    )
                }
                Via::Mercury { at, hz } => mercury::mail(
                    at,
                    &c.me,
                    &them,
                    *hz,
                    &mut x,
                    &mut progress,
                    &stopped,
                ),
                Via::Ardop { hz, polite } => {
                    let to = ardop::Target {
                        me: &c.me,
                        grid: &c.grid,
                        them: &them,
                        hz: *hz,
                        polite: *polite,
                    };
                    let mut meter = Meter::default();
                    let mut heard = |x: &[f64]| {
                        let (row, level) = meter.row(x);
                        let _ = tx.send(Report::Row(row, level));
                    };
                    // the radio is closed again before this is reported as over
                    open.map_or(Err("no radio".into()), |open| open()).and_then(|mut air| {
                        ardop::mail(&mut *air, &to, &mut x, &mut progress, &mut heard, &stopped)
                    })
                }
            };
            let _ = tx.send(Report::Over(trouble.map_or(r, Err)));
        });
        self.job = Some(Job { call, stop, rx, thread: Some(thread) });
        Ok(())
    }

    /// End the connection going on; `poll` tells when it is over.
    pub fn stop(&mut self) {
        if let Some(j) = &self.job {
            j.stop.store(true, Ordering::Relaxed);
            self.status = "Winlink: stopping".into();
        }
    }

    /// Take in what has happened since the last call.
    pub fn poll(&mut self) -> News {
        let mut news = News::default();
        let Some(j) = &self.job else { return news };
        let mut reports: Vec<Report> = Vec::new();
        loop {
            match j.rx.try_recv() {
                Ok(r) => reports.push(r),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    // the thread always says when it is over, unless it crashed
                    if !matches!(reports.last(), Some(Report::Over(_))) {
                        reports.push(Report::Over(Err("the connection broke off (a fault in Dispatch)".into())));
                    }
                    break;
                }
            }
        }
        let who = match j.call.via {
            Via::Internet { .. } => "Winlink over the Internet".to_string(),
            Via::Mercury { .. } => format!("{} by Mercury", j.call.them.to_ascii_uppercase()),
            Via::Ardop { .. } => format!("{} by ARDOP", j.call.them.to_ascii_uppercase()),
        };
        let mut changed = false;
        for r in reports {
            let line = match r {
                Report::Row(row, level) => {
                    self.rows.push(row);
                    self.level_dbfs = level;
                    continue;
                }
                Report::Calling => format!("calling {who}"),
                Report::Connected { call, hz } => format!("connected to {call}, {hz} Hz wide"),
                Report::Status { ptt, waiting, snr_db } => {
                    self.ptt = ptt;
                    let snr = snr_db.map(|s| format!(", SNR {s:.0} dB")).unwrap_or_default();
                    self.status = format!(
                        "Winlink: {who}{}{snr}, {waiting} bytes to go",
                        if ptt { ", sending" } else { "" }
                    );
                    continue;
                }
                Report::Mail(Event::Greeting(g)) => format!("the other side is {g}"),
                Report::Mail(Event::Note(n)) => n,
                Report::Mail(Event::Sent(m)) => {
                    changed = true;
                    format!("sent {}", self.title(Folder::Out, &m))
                }
                Report::Mail(Event::AlreadyThere(m)) => {
                    changed = true;
                    format!("they already had {}", self.title(Folder::Out, &m))
                }
                Report::Mail(Event::Deferred(m)) => {
                    format!("they do not want {} now; it stays in the outbox", self.title(Folder::Out, &m))
                }
                Report::Mail(Event::Received(m)) => {
                    changed = true;
                    news.received += 1;
                    format!("received \"{}\" from {}", m.subject, m.from)
                }
                Report::Mail(Event::TooLarge { mid, size }) => {
                    format!("left a large message waiting: {mid}, {size} bytes")
                }
                // told by the end of it all
                Report::Mail(Event::Finished | Event::Failed(_)) => continue,
                Report::Over(r) => {
                    news.over = true;
                    match r {
                        Ok(()) => "finished".to_string(),
                        Err(e) if e.to_ascii_lowercase().contains("unknown client type") => {
                            format!("ended: {NOT_APPROVED} ({e})")
                        }
                        Err(e) => format!("ended: {e}"),
                    }
                }
            };
            self.status = format!("Winlink: {line}");
            news.notes.push(format!("Winlink: {line}"));
            self.log.push(line);
        }
        if changed {
            self.mailbox = Mailbox::open(&self.dir);
        }
        if news.over {
            self.ptt = false;
            if let Some(t) = self.job.take().and_then(|mut j| j.thread.take()) {
                let _ = t.join();
            }
        }
        if self.log.len() > 500 {
            self.log.drain(..100);
        }
        news
    }

    fn title(&self, f: Folder, mid: &str) -> String {
        match self.mailbox.get(f, mid) {
            Some(e) => format!("\"{}\"", e.msg.subject),
            None => mid.into(),
        }
    }
}

impl Drop for Client {
    /// Closing Dispatch ends a contact on the air first, so nothing is left transmitting.
    fn drop(&mut self) {
        if let Some(mut j) = self.job.take() {
            j.stop.store(true, Ordering::Relaxed);
            if let Some(t) = j.thread.take() {
                let _ = t.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("dispatch-client-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }
    fn letter(from: &str, to: &[&str]) -> Message {
        let to = to.iter().map(|t| t.to_string()).collect();
        Message::new(from, to, "Hello", "All well.\n", 1_699_999_980.0)
    }
    fn call(server: &str) -> Call {
        Call {
            via: Via::Internet { server: server.into() },
            me: "n0aaa".into(),
            grid: "EM73".into(),
            them: String::new(),
            direct: false,
            largest: 50_000,
        }
    }

    /// Winlink's real servers refuse programs they don't know: say what that means.
    #[test]
    fn a_program_not_approved_is_explained() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = l.local_addr().unwrap().to_string();
        let t = std::thread::spawn(move || {
            let mut s = l.accept().unwrap().0;
            let mut b = [0; 2000];
            s.write_all(b"Callsign :\r").unwrap();
            let _ = s.read(&mut b).unwrap();
            s.write_all(b"Password :\r").unwrap();
            let _ = s.read(&mut b).unwrap();
            s.write_all(b"[WL2K-5.0-B2FWIHJM$]\r;PQ: 23753528\rCMS>\r").unwrap();
            let _ = s.read(&mut b).unwrap();
            let _ = s.write_all(b"*** Unknown client types are not allowed on production servers -- use cms-z.winlink.org - Disconnecting (1.2.3.4)\r");
        });
        let mut c = Client::open(&dir("refused"));
        c.set_password("SECRET", false).unwrap();
        c.start(call(&at), None).unwrap();
        let end = Instant::now() + Duration::from_secs(10);
        while c.running() && Instant::now() < end {
            c.poll();
            std::thread::sleep(Duration::from_millis(10));
        }
        t.join().unwrap();
        assert!(c.status.contains("ended: Winlink hasn't approved Dispatch"), "{}", c.status);
    }

    /// A server that takes the login and exchanges `mail`.
    fn server(mail: Vec<Message>) -> (String, JoinHandle<Vec<Event>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = l.local_addr().unwrap().to_string();
        let t = std::thread::spawn(move || {
            let mut s = l.accept().unwrap().0;
            let mut b = [0; 2000];
            s.write_all(b"Callsign :\r").unwrap();
            let _ = s.read(&mut b).unwrap();
            s.write_all(b"Password :\r").unwrap();
            let _ = s.read(&mut b).unwrap();
            let mut x = Exchange::new(
                exchange::Config {
                    call: "WL2K".into(),
                    them: "N0AAA".into(),
                    grid: "".into(),
                    password: None,
                    answering: true,
                    largest: 50_000,
                    have: Default::default(),
                },
                &mail,
            );
            let mut ev = Vec::new();
            loop {
                let _ = s.write_all(&x.take_output());
                ev.extend(x.take_events());
                match s.read(&mut b) {
                    Ok(n) if n > 0 && !x.finished() => x.receive(&b[..n]),
                    _ => return ev,
                }
            }
        });
        (at, t)
    }

    fn finish(c: &mut Client) -> (Vec<String>, usize) {
        let (mut notes, mut got, start) = (Vec::new(), 0, Instant::now());
        loop {
            let n = c.poll();
            notes.extend(n.notes);
            got += n.received;
            if n.over {
                return (notes, got);
            }
            assert!(start.elapsed() < Duration::from_secs(20), "{notes:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_connection_moves_the_mail() {
        let d = dir("moves");
        let mut c = Client::open(&d);
        let (up, down) = (letter("N0AAA", &["W1AW"]), letter("W1AW", &["N0AAA"]));
        c.mailbox.add(Folder::Out, up.clone()).unwrap();
        let (at, s) = server(vec![down.clone()]);
        assert!(c.start(call(&at), None).unwrap_err().contains("password"));
        c.set_password("secret", false).unwrap();
        c.start(call(&at), None).unwrap();
        assert!(c.start(call(&at), None).is_err(), "one at a time");
        let (notes, got) = finish(&mut c);
        assert_eq!((got, notes.last().unwrap().as_str()), (1, "Winlink: finished"));
        assert!(s.join().unwrap().contains(&Event::Received(Box::new(up.clone()))));
        for b in [&c.mailbox, &Mailbox::open(&d)] {
            assert!(b.outbox().is_empty() && b.unread() == 1);
            assert!(b.get(Folder::Sent, &up.mid).is_some() && b.get(Folder::In, &down.mid).is_some());
        }
        assert!(!notes.join("\n").contains("secret") && !d.join("password").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_message_that_cannot_be_saved_is_not_confirmed() {
        let d = dir("full");
        std::fs::create_dir_all(&d).unwrap();
        // a file where the folder should be
        std::fs::write(d.join("in"), "").unwrap();
        let mut c = Client::open(&d);
        c.set_password("x", false).unwrap();
        let (at, s) = server(vec![letter("W1AW", &["N0AAA"])]);
        c.start(call(&at), None).unwrap();
        let (notes, _) = finish(&mut c);
        assert!(notes.last().unwrap().contains("can't save"), "{notes:?}");
        assert!(!s.join().unwrap().iter().any(|e| matches!(e, Event::Sent(_))));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_password_is_kept_only_if_asked_and_only_for_us() {
        let d = dir("password");
        let mut c = Client::open(&d);
        c.set_password("pass word ", true).unwrap();
        assert_eq!(Client::open(&d).password.as_deref(), Some("pass word "));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let m = std::fs::metadata(d.join("password")).unwrap().permissions().mode();
            assert_eq!(m & 0o777, 0o600);
        }
        c.set_password("pass word ", false).unwrap();
        assert!(c.has_password() && !Client::open(&d).has_password());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_station_called_directly_gets_only_its_own_mail() {
        let d = dir("direct");
        let mut c = Client::open(&d);
        let own = letter("N0AAA", &["N0BBB"]);
        c.mailbox.add(Folder::Out, own.clone()).unwrap();
        c.mailbox.add(Folder::Out, letter("N0AAA", &["N0BBB", "W1AW"])).unwrap();
        c.mailbox.add(Folder::Out, letter("N0AAA", &["W1AW"])).unwrap();
        let mut k = Call {
            via: Via::Mercury { at: "127.0.0.1:1".into(), hz: 500 },
            them: "n0bbb".into(),
            direct: true,
            ..call("")
        };
        assert_eq!(c.offers(&k), [own]);
        assert!(c.check(&k).is_ok(), "no password needed");
        k.them = "someone@example.com".into();
        assert!(c.check(&k).is_err());
        k.direct = false;
        assert_eq!(c.offers(&k).len(), 3);
        k.me = "".into();
        assert!(c.check(&k).unwrap_err().contains("callsign"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
