// SPDX-License-Identifier: GPL-3.0-or-later
//! `dispatch-tui`: the Dispatch station in a terminal (macOS and Linux). The same engine and
//! session as the window (`dispatch-gui`), the same settings (~/.dispatch/gui.conf), log and
//! message store; drawn with ANSI escape codes, no libraries.
//!
//! Type a message and press Enter to send it; lines starting with / are commands (/help).
//! Tab changes mode, Up/Down pick a line (Enter on an empty prompt answers it), Ctrl-X halts
//! transmitting, Ctrl-C or /quit leaves.
//!
//! Copyright (C) 2026 Robert Larson (KQ4TGD). GNU General Public License, version 3 or later.

use dispatch_app::inbox::State;
use dispatch_app::op::{self, Mode, WF_BINS, WF_HZ};
use dispatch_app::session::{utc, utc_text, Kind, LogLine, Session, WfItem, RIGS};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const HELP: &str = "\
/ft8 /ft4 /js8 /rtty /cw /dispatch /swl  mode (or Tab)   /band B (/band: list them)  /start /stop
/tx HZ   TX offset (RTTY: centre)   /even /odd   FT8 period      /repeat on|off
/cq   fill a CQ     /hb   JS8 heartbeat     /r N   answer line N     /rs N   answer and send
/halt (or Ctrl-X)   /auto on|off  answer queries     /seq on|off  FT8 auto-sequence
/hbnet on|off  acknowledge heartbeats   /answer on|off  Dispatch calls   /forward on|off
/rev on|off  RTTY reverse (mark/space swapped)     /wpm N  CW sending speed
/rec   start or stop recording the received audio     /recdir [FOLDER|default]   where to
/sched   SWL recordings at set times (UTC), then back: /sched add 23:30 00:00 9650 am daily NAME
   (days: daily, weekdays, weekends, MTWTFSS with - for days off; add the word once before the name)
   /sched on N   /sched off N   /sched del N   /sched stop  end the one going on
/listen [DEVICE|off]  SWL: play the received audio on DEVICE (speakers)   /vol DB  its gain
/listenall on|off  play it in the other modes too
/up /down [KHZ]  SWL: step the dial (default 5 kHz)   /demod am|usb|lsb  SWL radio mode
/beacon MIN  (0 = off; needs you present)    /call X  /grid X  /groups @A,@B  /info TEXT
/rig auto|digirig-mobile|digirig-lite|cat|vox   /in NAME   /out NAME   /level DBFS
/inbox   list messages     /read N   /del N     /clear   clear the screen log
/report [N]  start a report (#CHECKIN, #SITREP, ...) with your grid and the time
/tak on|off|test|remove   reports heard go to TAK maps   /tak HOST:PORT|all   /tak stations on|off
/tak receive on|off   take markers from TAK devices   /tak list   show them, nearest first
/mail   Winlink mail: list it, and how to write, read, connect and call (/mail help)
/radio [ID]  choose your radio, or list them; shows how to connect and set it up
/tune   set the radio by CAT    /cattest   read its frequency    /quit   (Ctrl-C)
/freq [MHZ|preset|read]  show or set the dial (read: take the radio's by CAT)
Anything else is sent as typed (Enter on an empty line answers the selected line).";

const MAIL_HELP: &str = "\
/mail [out|sent|archive]   list messages (the inbox without a name)   /mail read N   /mail del N
/mail write TO[,TO...] | SUBJECT | TEXT   put a message in the outbox (\\n starts a new line)
/mail connect   exchange mail over the Internet     /mail stop   end the connection (or Ctrl-X)
/mail test on|off   connect to Winlink's test server, for programs not approved yet: only for tests
/mail call STATION [MHZ]   by radio, a gateway; the radio is tuned if it has CAT
/mail direct STATION [MHZ]   the same to another station: only messages for it alone are sent
/mail ardop [200|500|1000|2000] [check on|off]   call by ARDOP, built in; listens first, unless off
/mail mercury [HOST:PORT] [500|2300|2750]   call through Mercury: where it runs, how wide
/mail password PASSWORD   your Winlink account's, saved on this computer (- removes it)";

mod term {
    //! Raw terminal mode and window size, through the C library.
    use std::os::raw::{c_int, c_ulong, c_void};

    extern "C" {
        fn tcgetattr(fd: c_int, t: *mut c_void) -> c_int;
        fn tcsetattr(fd: c_int, opt: c_int, t: *const c_void) -> c_int;
        fn cfmakeraw(t: *mut c_void);
        fn ioctl(fd: c_int, req: c_ulong, ...) -> c_int;
        fn dup2(old: c_int, new: c_int) -> c_int;
    }

    /// Send standard error to `path` (messages from the radio layer would scribble over the
    /// screen).
    pub fn stderr_to(path: &std::path::Path) {
        use std::os::fd::IntoRawFd;
        if let Some(d) = path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Ok(f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let fd = f.into_raw_fd();
            // SAFETY: both descriptors are open; dup2 replaces descriptor 2.
            unsafe {
                dup2(fd, 2);
            }
        }
    }

    #[cfg(any(target_os = "macos", check_macos))]
    const TIOCGWINSZ: c_ulong = 0x4008_7468;
    #[cfg(not(any(target_os = "macos", check_macos)))]
    const TIOCGWINSZ: c_ulong = 0x5413;

    /// The terminal's settings, restored when dropped. (struct termios is under 256 bytes on
    /// macOS and Linux; it is only passed back and forth.)
    pub struct Raw([u64; 32]);

    impl Raw {
        pub fn enter() -> Result<Raw, String> {
            let mut old = [0u64; 32];
            // SAFETY: tcgetattr fills a struct termios, which fits in the buffer.
            if unsafe { tcgetattr(0, old.as_mut_ptr() as *mut c_void) } != 0 {
                return Err("standard input is not a terminal".into());
            }
            let mut raw = old;
            // SAFETY: as above; cfmakeraw only edits the struct.
            unsafe {
                cfmakeraw(raw.as_mut_ptr() as *mut c_void);
                tcsetattr(0, 0, raw.as_ptr() as *const c_void);
            }
            // alternate screen, hide cursor
            print!("\x1b[?1049h\x1b[?25l");
            Ok(Raw(old))
        }
    }

    impl Drop for Raw {
        fn drop(&mut self) {
            print!("\x1b[0m\x1b[?25h\x1b[?1049l");
            use std::io::Write;
            let _ = std::io::stdout().flush();
            // SAFETY: restores the struct read in enter().
            unsafe {
                tcsetattr(0, 0, self.0.as_ptr() as *const c_void);
            }
        }
    }

    /// (rows, columns), or 24x80 if the terminal will not say.
    pub fn size() -> (usize, usize) {
        let mut ws = [0u16; 4];
        // SAFETY: TIOCGWINSZ fills a struct winsize (four u16).
        let r = unsafe { ioctl(1, TIOCGWINSZ, ws.as_mut_ptr()) };
        if r == 0 && ws[0] > 0 && ws[1] > 0 {
            (ws[0] as usize, ws[1] as usize)
        } else {
            (24, 80)
        }
    }
}

enum Key {
    Char(char),
    Enter,
    Back,
    Tab,
    Up,
    Down,
    CtrlC,
    CtrlX,
    Esc,
}

/// Bytes from the keyboard -> keys (UTF-8 and the arrow-key escape sequences).
fn keys(rx: &mpsc::Receiver<u8>) -> Vec<Key> {
    let mut out = Vec::new();
    let mut buf: Vec<u8> = rx.try_iter().collect();
    let mut i = 0;
    while i < buf.len() {
        let b = buf[i];
        i += 1;
        match b {
            3 => out.push(Key::CtrlC),
            24 => out.push(Key::CtrlX),
            9 => out.push(Key::Tab),
            13 | 10 => out.push(Key::Enter),
            8 | 127 => out.push(Key::Back),
            27 => {
                if buf.get(i) == Some(&b'[') && i + 1 < buf.len() {
                    match buf[i + 1] {
                        b'A' => out.push(Key::Up),
                        b'B' => out.push(Key::Down),
                        _ => {}
                    }
                    i += 2;
                } else {
                    out.push(Key::Esc);
                }
            }
            b if (0x20..0x80).contains(&b) => out.push(Key::Char(b as char)),
            b if b >= 0xc0 => {
                let n = if b >= 0xf0 {
                    3
                } else if b >= 0xe0 {
                    2
                } else {
                    1
                };
                let end = (i + n).min(buf.len());
                let mut s = vec![b];
                s.extend_from_slice(&buf[i..end]);
                i = end;
                if let Ok(t) = std::str::from_utf8(&s) {
                    out.extend(t.chars().map(Key::Char));
                }
            }
            _ => {}
        }
    }
    buf.clear();
    out
}

/// 256-colour index for a waterfall level 0..1 (dark blue, blue, cyan, yellow, red, white).
fn colour(v: f32) -> u8 {
    const RAMP: [u8; 12] = [16, 17, 18, 19, 25, 31, 37, 43, 226, 214, 196, 231];
    RAMP[((v.clamp(0.0, 0.999)) * RAMP.len() as f32) as usize]
}

struct Tui {
    s: Session,
    input: String,
    /// Selected log line (index into s.lines), for Up/Down and Enter.
    sel: Option<usize>,
    rows: VecDeque<Vec<f32>>,
    marks: VecDeque<u8>, // 0 none, 1 slot, 2 tx, per row
    floor: f32,
    /// Lines of command output shown above the prompt until the next command.
    info: Vec<String>,
}

impl Tui {
    fn mode_name(&self) -> &'static str {
        self.s.mode().name()
    }

    /// Step the dial by `khz` (SWL).
    fn step(&mut self, khz: f64) {
        let Some(d) = self.s.dial_hz() else { return };
        let hz = (d as f64 + khz * 1000.0).round().max(0.0) as u64;
        match dispatch_app::session::parse_freq(&format!("{hz}hz")) {
            Ok(hz) => {
                self.s.set_freq(Some(hz));
                if self.s.cat_auto() && self.s.engine.is_none() && self.s.replay.is_empty() {
                    self.s.cat_tune();
                }
            }
            Err(e) => self.info = vec![e],
        }
    }

    fn set_mode(&mut self, m: &str) {
        self.s.cfg.set("mode", m);
        self.s.cfg.save();
        self.back_to_preset();
    }

    /// A mode or band change goes back to that mode's preset dial (and tunes, with CAT).
    fn back_to_preset(&mut self) {
        if self.s.custom_freq().is_some() {
            self.s.set_freq(None);
        }
        if self.s.cat_auto() && self.s.engine.is_none() && self.s.replay.is_empty() {
            self.s.cat_tune();
        }
    }

    fn start(&mut self) {
        let open = crate_opener(&self.s);
        self.s.start(open);
    }

    fn flag(&mut self, key: &str, arg: &str) {
        let on = matches!(arg, "on" | "1" | "yes");
        self.s.cfg.set(key, if on { "1" } else { "0" });
        self.s.cfg.save();
        self.info = vec![format!("{key} {}", if on { "on" } else { "off" })];
    }

    /// Markers received from TAK devices, nearest first.
    fn tak_list(&mut self) -> bool {
        use dispatch_app::geo;
        let home = geo::maidenhead(&self.s.cfg.get("grid", ""));
        let mut v: Vec<(f64, String)> = self
            .s
            .tak
            .received()
            .map(|m| {
                let grid = geo::to_maidenhead(m.place.at, 6);
                let way = home.map(|h| geo::distance_bearing(h.at, m.place.at));
                let far = way.map_or(String::new(), |(km, deg)| format!("  {km:.0} km at {deg:.0}"));
                let what = m.text.lines().next().unwrap_or("");
                (way.map_or(0.0, |w| w.0), format!("{grid}{far}  {}: {what}", m.call))
            })
            .collect();
        v.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        self.info = vec![match self.s.tak.receive_status() {
            s if s.is_empty() => "TAK: not receiving (/tak receive on)".into(),
            s => format!("TAK: {s}"),
        }];
        self.info.extend(v.into_iter().map(|l| l.1).take(20));
        true
    }

    fn sched(&mut self, arg: &str) {
        use dispatch_app::schedule::{days_text, parse_days, parse_time, time_text, Entry};
        if arg == "help" {
            let from = HELP.lines().skip_while(|l| !l.starts_with("/sched"));
            self.info = from.take(3).map(String::from).collect();
            return;
        }
        let (what, rest) = arg.split_once(' ').unwrap_or((arg, ""));
        let n = rest.trim().parse::<usize>().ok().and_then(|n| n.checked_sub(1));
        let n = n.filter(|&n| n < self.s.sched.entries.len());
        let r: Result<(), String> = (|| {
            match what {
                "" => return Ok(()),
                "stop" => {
                    self.s.schedule_stop();
                    return Ok(());
                }
                "add" => {
                    let w: Vec<&str> = rest.split_whitespace().collect();
                    let [a, b, freq, demod, days, ref name @ ..] = w[..] else {
                        return Err("/sched add 23:30 00:00 9650 am daily NAME".into());
                    };
                    let time = |s: &str| parse_time(s).ok_or(format!("not a time: {s}"));
                    let (a, b) = (time(a)?, time(b)?);
                    let once = name.first() == Some(&"once");
                    let e = Entry {
                        on: true,
                        days: parse_days(days).ok_or(format!("not days: {days}"))?,
                        start: a,
                        len: (b + 1440 - a) % 1440,
                        hz: dispatch_app::session::parse_freq(freq)?,
                        demod: demod.to_ascii_uppercase(),
                        once,
                        name: name[once as usize..].join(" "),
                    };
                    e.check()?;
                    self.s.sched.entries.push(e);
                    self.s.sched.entries.sort_by_key(|e| e.start);
                }
                "on" | "off" | "del" => {
                    let n = n.ok_or("which one? /sched lists them")?;
                    let e = &self.s.sched.entries[n];
                    if self.s.sched.running().is_some_and(|r| r.0 == e) {
                        return Err("it is going on now: /sched stop first".into());
                    }
                    if what == "del" {
                        self.s.sched.entries.remove(n);
                    } else {
                        self.s.sched.entries[n].on = what == "on";
                    }
                }
                _ => return Err(format!("unknown: /sched {what}")),
            }
            self.s.sched.save()
        })();
        let list = self.s.sched.entries.iter().enumerate().map(|(i, e)| {
            format!(
                "{:>2} {} {}-{} {}{} {}",
                i + 1,
                if e.on { "on " } else { "off" },
                time_text(e.start),
                time_text(e.start + e.len),
                days_text(e.days),
                if e.once { " once" } else { "" },
                e.title()
            )
        });
        self.info = list.collect();
        if self.info.is_empty() {
            self.info = vec!["nothing scheduled: /sched add 23:30 00:00 9650 am daily NAME".into()];
        }
        if let Err(e) = r {
            self.info.insert(0, e);
        }
    }

    fn mail(&mut self, arg: &str) {
        use dispatch_app::winlink::{message, Folder, Message};
        let (what, rest) = arg.split_once(' ').unwrap_or((arg, ""));
        let rest = rest.trim();
        // numbers are those of the folder listed last
        let folder = Folder::ALL
            .into_iter()
            .find(|f| f.name() == self.s.cfg.get("wl_folder", "in"))
            .unwrap_or(Folder::In);
        let nth = |s: &Session| {
            let n = rest.parse::<usize>().ok()?.checked_sub(1)?;
            s.mail.mailbox.list.iter().filter(|e| e.folder == folder).nth(n).cloned()
        };
        match what {
            "help" => self.info = MAIL_HELP.lines().map(String::from).collect(),
            "" | "in" | "out" | "sent" | "archive" => {
                let what = if what.is_empty() { "in" } else { what };
                self.s.cfg.set("wl_folder", what);
                let l = self.s.mail.mailbox.list.iter().filter(|e| e.folder.name() == what);
                self.info = l
                    .enumerate()
                    .take(12)
                    .map(|(i, e)| {
                        let who = match e.folder {
                            Folder::In | Folder::Archive => e.msg.from.clone(),
                            _ => e.msg.to.join(","),
                        };
                        let new = if e.unread { "NEW " } else { "" };
                        format!("{:>2} {} {who}  {new}{}", i + 1, message::date(e.msg.t), e.msg.subject)
                    })
                    .collect();
                if self.info.is_empty() {
                    self.info = vec![format!("Winlink {what}: no messages (/mail help)")];
                }
            }
            "read" => match nth(&self.s) {
                Some(e) => {
                    let m = &e.msg;
                    self.info = vec![
                        format!("{} from {} to {}", message::date(m.t), m.from, m.to.join(", ")),
                        m.subject.clone(),
                    ];
                    self.info.extend(m.body.lines().map(String::from));
                    for f in &m.files {
                        self.info.push(format!("[attachment {}, {} bytes]", f.name, f.data.len()));
                    }
                    self.s.mail.mailbox.set_read(e.folder, &m.mid);
                }
                None => self.info = vec!["/mail read N: a number from the list".into()],
            },
            "del" => match nth(&self.s) {
                Some(e) => {
                    if let Err(e) = self.s.mail.mailbox.delete(e.folder, &e.msg.mid) {
                        self.info = vec![format!("not deleted: {e}")];
                    }
                }
                None => self.info = vec!["/mail del N: a number from the list".into()],
            },
            "write" => {
                let p: Vec<&str> = rest.splitn(3, '|').map(str::trim).collect();
                let [to, subject, text] = p[..] else {
                    self.info = vec!["/mail write TO | SUBJECT | TEXT".into()];
                    return;
                };
                let me = self.s.cfg.get("call", "");
                let r = message::addresses(to).and_then(|to| {
                    let m = Message::new(&me, to, subject, &text.replace("\\n", "\n"), utc());
                    m.check()?;
                    let r = self.s.mail.mailbox.add(Folder::Out, m);
                    r.map_err(|e| format!("not saved: {e}"))
                });
                self.info = vec![match r {
                    Ok(()) => "in the outbox; /mail connect or /mail call sends it".into(),
                    Err(e) => format!("not sent: {e}"),
                }];
            }
            "password" if !rest.is_empty() => {
                let p = if rest == "-" { "" } else { rest };
                self.info = vec![match self.s.mail.set_password(p, true) {
                    Ok(()) if p.is_empty() => "Winlink password removed".into(),
                    Ok(()) => "Winlink password saved".into(),
                    Err(e) => e,
                }];
            }
            "ardop" | "mercury" => {
                self.s.cfg.set("wl_radio", what);
                for w in rest.split_whitespace() {
                    match w.parse::<u32>() {
                        Ok(hz) if what == "ardop" && dispatch_app::ardop::WIDTHS.contains(&hz) => {
                            self.s.cfg.set("ardop_hz", hz)
                        }
                        Ok(hz) if what == "mercury" && dispatch_app::mercury::WIDTHS.contains(&hz) => {
                            self.s.cfg.set("merc_hz", hz)
                        }
                        _ if what == "mercury" => self.s.cfg.set("merc_at", w),
                        _ if w == "check" => {}
                        _ if w == "on" || w == "off" => {
                            self.s.cfg.set("ardop_busy", if w == "on" { "1" } else { "0" })
                        }
                        _ => {
                            self.info = vec![format!("not a width ARDOP has: {w}")];
                            return;
                        }
                    }
                }
                self.s.cfg.save();
                let c = &self.s.cfg;
                self.info = vec![if what == "ardop" {
                    let first = if c.get("ardop_busy", "1") == "1" { "listens first" } else { "calls without listening" };
                    format!("/mail call uses ARDOP, {} Hz, and {first}", c.get("ardop_hz", "500"))
                } else {
                    let at = c.get("merc_at", "127.0.0.1:8300");
                    format!("/mail call uses Mercury at {at}, {} Hz", c.get("merc_hz", "500"))
                }];
            }
            "test" if rest == "on" || rest == "off" => {
                self.s.cfg.set("wl_test", if rest == "on" { "1" } else { "0" });
                self.s.cfg.save();
                self.info = vec![if rest == "on" {
                    "/mail connect uses Winlink's test server: mail may not be delivered".into()
                } else {
                    "/mail connect uses Winlink's real servers".into()
                }];
            }
            "connect" => {
                self.s.cfg.set("wl_via", "internet");
                self.s.mail_start(crate_opener(&self.s));
            }
            "call" | "direct" if !rest.is_empty() => {
                let (them, mhz) = rest.split_once(' ').unwrap_or((rest, ""));
                let dial = if mhz.trim().is_empty() {
                    String::new()
                } else {
                    match dispatch_app::session::parse_freq(mhz) {
                        Ok(hz) => hz.to_string(),
                        Err(e) => {
                            self.info = vec![e];
                            return;
                        }
                    }
                };
                let radio = self.s.cfg.get("wl_radio", "ardop");
                self.s.cfg.set("wl_via", radio);
                self.s.cfg.set("wl_them", them.to_ascii_uppercase());
                self.s.cfg.set("wl_dial", dial);
                self.s.cfg.set("wl_direct", if what == "direct" { "1" } else { "0" });
                self.s.cfg.save();
                self.s.mail_start(crate_opener(&self.s));
            }
            "stop" => self.s.mail.stop(),
            _ => self.info = MAIL_HELP.lines().map(String::from).collect(),
        }
    }

    fn line_heard(&self, n: usize) -> Option<usize> {
        // lines are numbered from the newest (1) back
        self.s.lines.len().checked_sub(n)
    }

    /// Run a /command. Returns false to quit.
    fn command(&mut self, cmd: &str) -> bool {
        let (c, arg) = cmd.split_once(' ').unwrap_or((cmd, ""));
        let arg = arg.trim();
        self.info.clear();
        match c {
            "/quit" | "/q" | "/exit" => return false,
            "/help" | "/h" | "/?" => self.info = HELP.lines().map(String::from).collect(),
            "/ft8" => self.set_mode("FT8"),
            "/js8" => self.set_mode("JS8"),
            "/rtty" => self.set_mode("RTTY"),
            "/dispatch" => self.set_mode("DISPATCH"),
            "/ft4" => self.set_mode("FT4"),
            "/cw" => self.set_mode("CW"),
            "/swl" => self.set_mode("SWL"),
            "/band" => {
                let mode = self.s.mode().name().to_ascii_lowercase();
                let bands = dispatch_app::cat::bands(&mode);
                match bands.iter().find(|b| b.eq_ignore_ascii_case(arg)) {
                    Some(b) => {
                        self.s.set_band(b);
                        self.back_to_preset();
                    }
                    None => {
                        self.info = vec![format!("bands for {}:", self.s.mode().name())];
                        for b in bands {
                            let f = dispatch_app::cat::preset(&mode, b).unwrap_or(0);
                            let note = dispatch_app::cat::preset_note(&mode, b);
                            self.info
                                .push(format!("  {b:7} {:9.4} MHz  {note}", f as f64 / 1e6));
                        }
                    }
                }
            }
            "/up" | "/down" => {
                let k: f64 = arg.parse().unwrap_or(5.0);
                self.step(if c == "/up" { k } else { -k });
            }
            "/demod" => match arg.to_ascii_uppercase().as_str() {
                d @ ("AM" | "USB" | "LSB") => {
                    self.s.cfg.set("swl_demod", d);
                    self.s.cfg.save();
                    if self.s.mode() == Mode::Swl
                        && self.s.cat_auto()
                        && self.s.engine.is_none()
                        && self.s.replay.is_empty()
                    {
                        self.s.cat_tune();
                    }
                    self.info = vec![format!("SWL in {d}")];
                }
                _ => self.info = vec!["/demod am|usb|lsb".into()],
            },
            "/listen" => match arg {
                "" => {
                    let cur = self.s.cfg.get("listen_out", "");
                    self.info = vec![format!(
                        "listening on: {}",
                        if cur.is_empty() { "off" } else { &cur }
                    )];
                    self.info.push("output devices:".into());
                    for d in dispatch_radio::hw::device_names(false) {
                        self.info.push(format!("  {d}"));
                    }
                }
                a => {
                    let v = if a == "off" { "" } else { a };
                    self.s.cfg.set("listen_out", v);
                    self.s.cfg.save();
                    self.info = vec![if v.is_empty() {
                        "listening off".into()
                    } else {
                        format!("listening on {v} (from the next /start)")
                    }];
                }
            },
            "/vol" => match arg.parse::<f64>() {
                Ok(d) if (-20.0..=30.0).contains(&d) => {
                    self.s.cfg.set("listen_db", format!("{d:.0}"));
                    self.s.cfg.save();
                }
                _ => self.info = vec!["/vol DB, -20 to 30".into()],
            },
            "/listenall" => self.flag("listen_all", arg),
            "/wpm" => match arg.parse::<f64>() {
                Ok(w) if (5.0..=50.0).contains(&w) => {
                    self.s.cfg.set("cw_wpm", format!("{w:.0}"));
                    self.s.cfg.save();
                }
                _ => self.info = vec!["/wpm N, 5 to 50".into()],
            },
            "/rec" => {
                if self.s.rec.is_some() {
                    self.s.stop_rec();
                } else {
                    self.s.start_rec(None);
                }
                self.info = vec![self.s.status.clone()];
            }
            "/recdir" => {
                let dir = if arg == "default" { "" } else { arg };
                self.info = vec![match dispatch_app::rec::folder(dir) {
                    Err(e) => format!("/recdir: {e}"),
                    Ok(_) => {
                        if !arg.is_empty() {
                            self.s.cfg.set("rec_dir", dir);
                            self.s.cfg.save();
                        }
                        format!("recordings go to {}", self.s.rec_folder().display())
                    }
                }];
            }
            "/freq" => match arg {
                "" => {
                    self.info = vec![match self.s.dial_hz() {
                        Some(h) => format!(
                            "dial {:.4} MHz{}",
                            h as f64 / 1e6,
                            if self.s.custom_freq().is_some() { " (set by you)" } else { " (preset)" }
                        ),
                        None => "no dial frequency".into(),
                    }]
                }
                "preset" => {
                    self.s.set_freq(None);
                    if self.s.cat_auto() && self.s.engine.is_none() {
                        self.s.cat_tune();
                    }
                }
                "read" => self.s.cat_read(),
                f => match dispatch_app::session::parse_freq(f) {
                    Ok(hz) => {
                        self.s.set_freq(Some(hz));
                        if self.s.cat_auto() && self.s.engine.is_none() {
                            self.s.cat_tune();
                        }
                    }
                    Err(e) => self.info = vec![e],
                },
            },
            "/start" => {
                if self.s.engine.is_none() {
                    self.start();
                }
            }
            "/stop" => self.s.stop(),
            "/tx" => match arg.parse::<f64>() {
                Ok(hz) if (200.0..=2900.0).contains(&hz) => {
                    self.s.tx_hz = hz.round();
                    let v = format!("{:.0}", self.s.tx_hz);
                    self.s.cfg.set("tx_hz", v);
                    self.s.cfg.save();
                }
                _ => self.info = vec!["/tx HZ, 200 to 2900".into()],
            },
            "/even" => self.s.tx_even = true,
            "/odd" => self.s.tx_even = false,
            "/repeat" => self.s.repeat = matches!(arg, "on" | "1" | "yes"),
            "/halt" => self.s.halt(),
            "/cq" => {
                let call = self.s.cfg.get("call", "");
                let grid = dispatch_app::op::grid4(&self.s.cfg.get("grid", ""));
                self.s.tx_text = match self.s.mode() {
                    Mode::Ft8 | Mode::Ft4 => format!("CQ {call} {grid}"),
                    Mode::Js8 => "CQ CQ CQ".into(),
                    Mode::Cw => format!("CQ CQ CQ DE {call} {call} K"),
                    _ => format!("CQ CQ CQ DE {call} {call} {call} PSE K"),
                };
                self.info = vec![format!("ready: {}  (Enter to send)", self.s.tx_text)];
            }
            "/hb" => {
                self.s.tx_text = "HB".into();
                self.s.send();
            }
            "/r" | "/rs" => match arg.parse::<usize>().ok().and_then(|n| self.line_heard(n)) {
                Some(i) => {
                    self.s.clicked_line((i, c == "/rs"));
                    self.info = vec![format!("ready: {}", self.s.tx_text)];
                }
                None => self.info = vec!["/r N: N is the number at the left of a line".into()],
            },
            "/auto" => self.flag("auto_reply", arg),
            "/seq" => self.flag("auto_seq", arg),
            "/hbnet" => self.flag("hb_net", arg),
            "/answer" => self.flag("answer", arg),
            "/forward" => self.flag("forward", arg),
            "/rev" => self.flag("rtty_rev", arg),
            "/beacon" => {
                let m: u32 = arg.parse().unwrap_or(0);
                self.s.cfg.set("beacon_min", m);
                self.s.cfg.save();
                self.info = vec![if m == 0 {
                    "beacon off".into()
                } else {
                    format!("beacon every {m} min (you must be present)")
                }];
            }
            "/call" | "/grid" | "/groups" | "/info" | "/status" => {
                self.s.cfg.set(&c[1..], arg.to_ascii_uppercase());
                self.s.cfg.save();
            }
            "/rig" if RIGS.iter().any(|r| r.0 == arg) => {
                self.s.cfg.set("rig", arg);
                self.s.cfg.save();
                self.info = vec!["rig set; /stop and /start to use it".into()];
            }
            "/in" | "/out" => {
                let k = if c == "/in" { "input" } else { "output" };
                self.s.cfg.set(k, arg);
                self.s.cfg.save();
            }
            "/level" => {
                if let Ok(v) = arg.parse::<f64>() {
                    self.s
                        .cfg
                        .set("tx_dbfs", format!("{:.0}", v.clamp(-30.0, 0.0)));
                    self.s.cfg.save();
                }
            }
            "/inbox" => {
                let me = self.s.cfg.get("call", "").to_ascii_uppercase();
                let msgs = self.s.with_inbox(|ib| ib.msgs.clone());
                self.info = if msgs.is_empty() {
                    vec!["no stored messages".into()]
                } else {
                    msgs.iter()
                        .rev()
                        .take(12)
                        .map(|m| {
                            let (_, hms) = utc_text(m.t);
                            let st = match (m.to.eq_ignore_ascii_case(&me), m.state) {
                                (true, State::New) => "NEW",
                                (true, _) => "read",
                                (false, State::Delivered) => "delivered",
                                (false, _) => "held",
                            };
                            format!("#{} {hms} {} > {} [{st}] {}", m.id, m.from, m.to, m.text)
                        })
                        .collect()
                };
            }
            "/read" | "/del" => {
                if let Ok(id) = arg.parse::<u32>() {
                    if c == "/read" {
                        self.s.with_inbox(|ib| ib.set_state(id, State::Read));
                    } else {
                        self.s.with_inbox(|ib| ib.delete(id));
                    }
                }
            }
            "/mail" => self.mail(arg),
            "/sched" => self.sched(arg),
            "/tak" => {
                match arg {
                    "" => {}
                    "on" | "off" => self.flag("tak", arg),
                    "test" => self.s.tak_test(),
                    "remove" => self.s.tak_remove(),
                    "receive on" => self.flag("tak_in", "on"),
                    "receive off" => self.flag("tak_in", "off"),
                    "list" => return self.tak_list(),
                    "stations on" => self.flag("tak_stations", "on"),
                    "stations off" => self.flag("tak_stations", "off"),
                    addr => {
                        let addr = if addr == "all" { "" } else { addr };
                        self.s.cfg.set("tak_addr", addr);
                        self.s.cfg.save();
                    }
                }
                let t = self.s.tak_settings();
                let on = if t.on { "on" } else { "off" };
                self.info = vec![format!("TAK {on}, to {}; {}", t.addr, self.s.tak.status())];
                if self.s.cfg.get("tak_in", "0") == "1" {
                    self.s.tak.receive(true, utc());
                    self.info.push(format!("Receiving: {}", self.s.tak.receive_status()));
                }
            }
            "/report" => {
                let menu = dispatch_app::report::MENU;
                match arg.parse::<usize>().ok().and_then(|n| menu.get(n.wrapping_sub(1))) {
                    Some((_, tag, status)) => {
                        self.s.start_report(tag, status);
                        self.info = vec![format!("ready: {}", self.s.tx_text)];
                    }
                    None => {
                        self.info = vec!["/report N starts a report:".into()];
                        let all: Vec<String> = menu
                            .iter()
                            .enumerate()
                            .map(|(i, m)| format!("{}={}", i + 1, m.0))
                            .collect();
                        self.info.extend(all.chunks(4).map(|c| c.join("   ")));
                    }
                }
            }
            "/clear" => self.s.lines.clear(),
            "/tune" => {
                self.s.cat_tune();
            }
            "/cattest" => self.s.cat_test(),
            "/radio" | "/setup" => {
                let id = if arg.is_empty() {
                    self.s.cfg.get("radio", "")
                } else {
                    arg.to_string()
                };
                match dispatch_app::radios::find(&id) {
                    Some(r) => {
                        if !arg.is_empty() {
                            self.s.set_radio(r.id);
                        }
                        self.info = vec![format!("{} ({})", r.name, r.id)];
                        self.info.extend(r.instructions());
                    }
                    None => {
                        self.info = vec!["/radio ID chooses your radio:".into()];
                        let all: Vec<String> = dispatch_app::radios::RADIOS
                            .iter()
                            .map(|r| format!("{}={}", r.id, r.name))
                            .collect();
                        self.info.extend(all.chunks(3).map(|c| c.join("   ")));
                    }
                }
            }
            _ => self.info = vec![format!("unknown command {c}; /help lists them")],
        }
        true
    }

    fn feed(&mut self, keep: usize) {
        for it in std::mem::take(&mut self.s.wf_out) {
            match it {
                WfItem::Row(r) => {
                    let mut v: Vec<f32> = r.iter().copied().filter(|x| x.is_finite()).collect();
                    if !v.is_empty() {
                        v.sort_by(|a, b| a.total_cmp(b));
                        let med = v[v.len() / 2];
                        self.floor += 0.1 * (med - self.floor);
                        if (med - self.floor).abs() > 30.0 {
                            self.floor = med;
                        }
                    }
                    self.rows.push_front(r);
                    self.marks.push_front(0);
                }
                WfItem::Slot => {
                    if let Some(m) = self.marks.front_mut() {
                        *m = 1;
                    }
                }
                WfItem::Tx => {
                    if let Some(m) = self.marks.front_mut() {
                        *m = 2;
                    }
                }
            }
        }
        self.rows.truncate(keep);
        self.marks.truncate(keep);
    }

    fn draw(&mut self) -> String {
        let (h, w) = term::size();
        let w = w.max(40);
        let mut o = String::with_capacity(h * w * 4);
        o.push_str("\x1b[H");
        // status bar
        let now = utc();
        let (_, hms) = utc_text(now);
        let mode = self.s.mode();
        let slot_s = mode.slot_s();
        let into = now.rem_euclid(slot_s);
        let dial = self
            .s
            .dial_hz()
            .map(|hz| {
                let rm = if mode == Mode::Swl {
                    self.s.swl_demod()
                } else {
                    "DIG".into()
                };
                if hz < 1_800_000 {
                    format!("{} kHz {rm}", hz / 1000)
                } else {
                    format!("{:.3} MHz {rm}", hz as f64 / 1e6)
                }
            })
            .unwrap_or_default();
        let me = self.s.cfg.get("call", "").to_ascii_uppercase();
        let unread = self.s.with_inbox(|ib| ib.unread(&me));
        let state = if let Some(m) = self.s.mail.modem() {
            format!("{}{}", m.to_uppercase(), if self.s.transmitting { " TX" } else { "" })
        } else if self.s.engine.is_none() {
            "STOPPED (/start)".to_string()
        } else if self.s.transmitting {
            "TX".to_string()
        } else {
            "RX".to_string()
        };
        let state = match &self.s.rec {
            Some(r) => {
                let t = r.seconds() as u64;
                format!("{state} REC {:02}:{:02}", t / 60, t % 60)
            }
            None => state,
        };
        let autos: Vec<&str> = [
            ("auto_reply", "auto"),
            ("auto_seq", "seq"),
            ("hb_net", "hbnet"),
            ("forward", "fwd"),
            ("rtty_rev", "rev"),
        ]
        .iter()
        .filter(|(k, _)| self.s.cfg.get(k, "0") == "1")
        .map(|(_, n)| *n)
        .collect();
        let beacon = self.s.cfg.get("beacon_min", "0");
        let bar = format!(
            " {} {} {} | {} | {} | {hms} {}{:>2}s | RX {:5.1} dBFS | {}{}{}",
            me,
            self.mode_name(),
            self.s.band(),
            dial,
            state,
            if !mode.slotted() {
                ""
            } else if op::is_even_in(now - into, slot_s) {
                "even "
            } else {
                "odd "
            },
            into as u32,
            self.s.level_dbfs,
            if unread > 0 {
                format!("✉ {unread} | ")
            } else {
                String::new()
            },
            if autos.is_empty() {
                String::new()
            } else {
                format!("[{}] ", autos.join(" "))
            },
            if beacon != "0" {
                format!("beacon {beacon}m")
            } else {
                String::new()
            },
        );
        let bg = if self.s.transmitting { "41" } else { "44" };
        o.push_str(&format!("\x1b[{bg};97;1m{}\x1b[0m\r\n", fit(&bar, w)));
        // waterfall: two rows per text line, half blocks
        let wf_lines = (h / 5).clamp(3, 10);
        self.feed(wf_lines * 2);
        let col_of = |hz: f64| ((hz / WF_HZ) * w as f64) as usize;
        for l in 0..wf_lines {
            for c in 0..w {
                let b0 = c * WF_BINS / w;
                let b1 = ((c + 1) * WF_BINS / w).max(b0 + 1);
                let val = |r: usize| -> (u8, u8) {
                    match self.rows.get(r) {
                        Some(row) => {
                            let v = row[b0..b1.min(row.len())]
                                .iter()
                                .cloned()
                                .fold(f32::MIN, f32::max);
                            let m = self.marks.get(r).copied().unwrap_or(0);
                            let col = colour((v - self.floor + 3.0) / 35.0);
                            (col, m)
                        }
                        None => (16, 0),
                    }
                };
                let (top, mt) = val(2 * l);
                let (bot, mb) = val(2 * l + 1);
                let top = match mt {
                    2 => 196,
                    1 if c % 2 == 0 => 240,
                    _ => top,
                };
                let bot = match mb {
                    2 => 196,
                    1 if c % 2 == 0 => 240,
                    _ => bot,
                };
                o.push_str(&format!("\x1b[38;5;{top};48;5;{bot}m▀"));
            }
            o.push_str("\x1b[0m\r\n");
        }
        // scale with markers
        let mut scale: Vec<char> = vec!['─'; w];
        for k in 1..6 {
            let c = col_of(k as f64 * 500.0);
            let label = format!("{}", k * 500);
            for (j, ch) in label.chars().enumerate() {
                if c + j < w {
                    scale[c + j] = ch;
                }
            }
        }
        let (m0, m1) = match self.s.mode() {
            Mode::Ft8 | Mode::Js8 => (self.s.tx_hz, self.s.tx_hz + 50.0),
            Mode::Ft4 => (self.s.tx_hz, self.s.tx_hz + 83.0),
            Mode::Rtty => (self.s.tx_hz - 85.0, self.s.tx_hz + 85.0),
            Mode::Cw => (self.s.tx_hz - 15.0, self.s.tx_hz + 15.0),
            Mode::Dispatch => (1000.0, 1500.0),
            Mode::Swl => (0.0, 0.0),
        };
        let line: String = scale.iter().collect();
        let (a, b) = (col_of(m0).min(w - 1), col_of(m1).clamp(col_of(m0) + 1, w));
        let pre: String = line.chars().take(a).collect();
        let mid: String = line.chars().skip(a).take(b - a).collect();
        let post: String = line.chars().skip(b).collect();
        o.push_str(&format!(
            "\x1b[90m{pre}\x1b[0;41;97m{mid}\x1b[0;90m{post}\x1b[0m\r\n"
        ));
        // log area
        let used = 1 + wf_lines + 1;
        let bottom = 2 + self.info.len().min(h / 2);
        let n = h.saturating_sub(used + bottom);
        if matches!(self.s.mode(), Mode::Rtty | Mode::Cw) {
            // the received text, wrapped, newest at the bottom
            let mut wrapped: Vec<String> = Vec::new();
            for l in self.s.rtty_text.split('\n') {
                let cs: Vec<char> = l.chars().collect();
                if cs.is_empty() {
                    wrapped.push(String::new());
                }
                for ch in cs.chunks(w) {
                    wrapped.push(ch.iter().collect());
                }
            }
            let start = wrapped.len().saturating_sub(n);
            for i in 0..n {
                let t = wrapped.get(start + i).cloned().unwrap_or_default();
                o.push_str(&format!("\x1b[32m{}\x1b[0m\x1b[K\r\n", fit(&t, w)));
            }
        } else {
            let len = self.s.lines.len();
            let start = len.saturating_sub(n);
            for i in 0..n {
                let idx = start + i;
                match self.s.lines.get(idx) {
                    Some(l) => {
                        let num = len - idx;
                        let text = format!("{num:>3} {}", line_text(l));
                        let style = if Some(idx) == self.sel {
                            "\x1b[7m"
                        } else if l.mine {
                            "\x1b[30;43;1m"
                        } else {
                            match &l.kind {
                                Kind::Tx { .. } => "\x1b[91m",
                                Kind::Note => "\x1b[90m",
                                Kind::Error => "\x1b[31;1m",
                                Kind::Js8Msg => "\x1b[92m",
                                Kind::Rx(h)
                                    if h.text.starts_with("CQ ") || h.text.contains("@ALLCALL") =>
                                {
                                    "\x1b[32m"
                                }
                                _ => "",
                            }
                        };
                        o.push_str(&format!("{style}{}\x1b[0m\x1b[K\r\n", fit(&text, w)));
                    }
                    None => o.push_str("\x1b[K\r\n"),
                }
            }
        }
        for l in self.info.iter().take(h / 2) {
            o.push_str(&format!("\x1b[36m{}\x1b[0m\x1b[K\r\n", fit(l, w)));
        }
        // status and prompt
        let tx = if self.s.mode().is_ftx() {
            format!(
                " [{}{}]",
                if self.s.tx_even { "even" } else { "odd" },
                if self.s.repeat { ", repeat" } else { "" }
            )
        } else {
            String::new()
        };
        o.push_str(&format!(
            "\x1b[90m{}\x1b[0m\x1b[K\r\n",
            fit(
                &format!("{}{tx}  TX {:.0} Hz", self.s.status, self.s.tx_hz),
                w
            )
        ));
        let prompt = format!("> {}", self.input);
        let shown: String = prompt
            .chars()
            .skip(prompt.chars().count().saturating_sub(w - 1))
            .collect();
        o.push_str(&format!("\x1b[1m{shown}\x1b[7m \x1b[0m\x1b[K"));
        o.push_str("\x1b[J");
        o
    }
}

fn fit(s: &str, w: usize) -> String {
    let n = s.chars().count();
    if n > w {
        s.chars().take(w).collect()
    } else {
        format!("{s}{}", " ".repeat(w - n))
    }
}

fn line_text(l: &LogLine) -> String {
    let (_, hms) = utc_text(l.t);
    match &l.kind {
        Kind::Rx(h) => format!(
            "{hms} {:+3.0} {:+4.1} {:4.0} {}",
            h.snr_db, h.dt_s, h.freq_hz, h.text
        ),
        Kind::Tx { hz } => format!("{hms}  TX       {hz:4.0} {}", l.text),
        Kind::Js8Msg => format!("{hms}  » {}", l.text),
        Kind::Dispatch { snr_db, .. } if snr_db.is_finite() => {
            format!("{hms} {snr_db:+3.0}            {}", l.text)
        }
        Kind::Dispatch { .. } => format!("{hms}                {}", l.text),
        Kind::Note => format!("{hms}  -- {}", l.text),
        Kind::Error => format!("{hms}  !! {}", l.text),
    }
}

fn crate_opener(s: &Session) -> dispatch_app::session::Opener {
    dispatch_radio::opener(&s.cfg, &s.replay)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let replay = match args.first().map(|s| s.as_str()) {
        Some("--replay") => args[1..].to_vec(),
        Some("--version") | Some("-V") => {
            println!("dispatch-tui {}", env!("CARGO_PKG_VERSION"));
            return;
        }
        Some("--help") | Some("-h") => {
            println!(
                "usage: dispatch-tui [--replay FILE_OR_FOLDER...]\n\n{HELP}\n\nSettings are shared \
                 with dispatch-gui (~/.dispatch/gui.conf)."
            );
            return;
        }
        Some(a) => {
            eprintln!("usage: dispatch-tui [--replay FILE_OR_FOLDER...]  (unknown argument {a})");
            std::process::exit(2);
        }
        None => Vec::new(),
    };
    let raw = match term::Raw::enter() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("dispatch-tui: {e}");
            std::process::exit(1);
        }
    };
    // engine messages printed to stderr would scribble over the screen: send them to a file
    term::stderr_to(&dispatch_app::session::conf_dir().join("tui.log"));
    let (tx, rx) = mpsc::channel::<u8>();
    std::thread::spawn(move || {
        let mut b = [0u8; 64];
        let mut stdin = std::io::stdin();
        while let Ok(n) = stdin.read(&mut b) {
            if n == 0 {
                break;
            }
            for &x in &b[..n] {
                if tx.send(x).is_err() {
                    return;
                }
            }
        }
    });
    let mut t = Tui {
        s: Session::new(replay),
        input: String::new(),
        sel: None,
        rows: VecDeque::new(),
        marks: VecDeque::new(),
        floor: -100.0,
        info: vec!["Type /help for commands. /start begins receiving.".into()],
    };
    if !t.s.cfg.get("call", "").is_empty() {
        t.start();
    } else {
        t.info = vec!["Set your callsign first: /call KQ4TGD, /grid FM16, then /start".into()];
    }
    let mut out = std::io::stdout();
    let mut last = Instant::now() - Duration::from_secs(1);
    'run: loop {
        for k in keys(&rx) {
            match k {
                Key::CtrlC => break 'run,
                Key::CtrlX => t.s.halt(),
                Key::Esc => {
                    t.sel = None;
                    t.input.clear();
                }
                Key::Tab => {
                    let next = match t.s.mode() {
                        Mode::Ft8 => "FT4",
                        Mode::Ft4 => "JS8",
                        Mode::Js8 => "RTTY",
                        Mode::Rtty => "CW",
                        Mode::Cw => "DISPATCH",
                        Mode::Dispatch => "SWL",
                        Mode::Swl => "FT8",
                    };
                    t.set_mode(next);
                }
                Key::Up => {
                    let n = t.s.lines.len();
                    if n > 0 {
                        t.sel = Some(t.sel.map(|i| i.saturating_sub(1)).unwrap_or(n - 1));
                    }
                }
                Key::Down => {
                    t.sel = t
                        .sel
                        .and_then(|i| (i + 1 < t.s.lines.len()).then_some(i + 1));
                }
                Key::Back => {
                    t.input.pop();
                }
                Key::Char(c) => t.input.push(c),
                Key::Enter => {
                    let line = std::mem::take(&mut t.input);
                    let line = line.trim();
                    if line.starts_with('/') {
                        if !t.command(line) {
                            break 'run;
                        }
                    } else if !line.is_empty() {
                        t.s.tx_text = line.to_string();
                        t.s.send();
                        t.info.clear();
                    } else if let Some(i) = t.sel.take() {
                        // answer the selected line
                        t.s.clicked_line((i, false));
                        t.input = t.s.tx_text.clone();
                    }
                }
            }
        }
        t.s.poll();
        t.s.schedule_poll(utc());
        if std::mem::take(&mut t.s.restart) {
            t.start();
        }
        dispatch_radio::update_monitor(&t.s);
        if std::mem::take(&mut t.s.new_for_me) {
            print!("\x07"); // bell
        }
        if last.elapsed() >= Duration::from_millis(120) {
            last = Instant::now();
            let frame = t.draw();
            let _ = out.write_all(frame.as_bytes());
            let _ = out.flush();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    t.s.stop();
    drop(raw);
}
