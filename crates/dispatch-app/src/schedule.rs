// SPDX-License-Identifier: GPL-3.0-or-later
//! The SWL schedule: at a set time the session goes to SWL on a set frequency and records, and
//! at the end goes back to the mode and frequency it had.
//!
//! Kept in ~/.dispatch/swl-schedule.txt, one entry to a line, separated by tabs: on/off, days
//! ("MTWTFSS" with "-" for days left out, by the UTC day it starts), start (HH:MM UTC),
//! minutes, frequency in kHz, AM/USB/LSB, weekly/once, name.

use crate::cat::Cat;
use crate::op::Mode;
use crate::session::{cat_settings, utc_text, Session};
use std::path::{Path, PathBuf};

pub const EVERY_DAY: u8 = 0x7f;
const DAYS: &[u8; 7] = b"MTWTFSS";
/// A message being sent may hold a slot up this long.
const HOLD_S: f64 = 300.0;
/// Between attempts to tune the radio.
const RETRY_S: f64 = 15.0;

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub on: bool,
    /// Bit 0 is Monday; the UTC day on which the slot starts.
    pub days: u8,
    /// Start, minutes after 00:00 UTC.
    pub start: u32,
    /// Length, minutes: less than a day.
    pub len: u32,
    pub hz: u64,
    /// "AM", "USB" or "LSB".
    pub demod: String,
    /// Turned off after it has run.
    pub once: bool,
    pub name: String,
}

impl Default for Entry {
    fn default() -> Entry {
        Entry {
            on: true,
            days: EVERY_DAY,
            start: 0,
            len: 30,
            hz: 0,
            demod: "AM".into(),
            once: false,
            name: String::new(),
        }
    }
}

/// "2330", "23:30" or "930" as minutes after midnight.
pub fn parse_time(s: &str) -> Option<u32> {
    let s = s.trim().trim_end_matches(['z', 'Z']);
    let (h, m) = match s.split_once(':') {
        Some(p) => p,
        None if (3..=4).contains(&s.len()) && s.is_ascii() => s.split_at(s.len() - 2),
        None => return None,
    };
    let n = |t: &str| (t.len() <= 2 && t.bytes().all(|b| b.is_ascii_digit())).then(|| t.parse().ok())?;
    let (h, m): (u32, u32) = (n(h)?, n(m)?);
    (h < 24 && m < 60).then_some(h * 60 + m)
}

pub fn time_text(min: u32) -> String {
    format!("{:02}:{:02}", min / 60 % 24, min % 60)
}

pub fn days_text(days: u8) -> String {
    (0..7).map(|i| if days >> i & 1 == 1 { DAYS[i] as char } else { '-' }).collect()
}

/// "MTWTFSS" with "-" for days left out, or "daily", "weekdays", "weekends".
pub fn parse_days(s: &str) -> Option<u8> {
    match s.to_ascii_lowercase().as_str() {
        "daily" => return Some(EVERY_DAY),
        "weekdays" => return Some(0x1f),
        "weekends" => return Some(0x60),
        _ => {}
    }
    let b = s.as_bytes();
    if b.len() != 7 {
        return None;
    }
    let mut d = 0;
    for i in 0..7 {
        match b[i].to_ascii_uppercase() {
            c if c == DAYS[i] => d |= 1 << i,
            b'-' => {}
            _ => return None,
        }
    }
    Some(d)
}

impl Entry {
    /// What is wrong with it, to tell the operator.
    pub fn check(&self) -> Result<(), String> {
        if self.days & EVERY_DAY == 0 {
            return Err("choose at least one day".into());
        }
        if self.start >= 1440 || !(1..1440).contains(&self.len) {
            return Err("a slot is 1 minute to 23 hours 59 long".into());
        }
        if !(150_000..=56_000_000).contains(&self.hz) {
            return Err("give a frequency within 0.15-56 MHz".into());
        }
        if !["AM", "USB", "LSB"].contains(&self.demod.as_str()) {
            return Err("choose AM, USB or LSB".into());
        }
        Ok(())
    }

    /// The slot going on at `t` or, failing that, the next one: start and end.
    pub fn slot(&self, t: f64) -> Option<(f64, f64)> {
        if self.check().is_err() {
            return None;
        }
        let today = (t / 86_400.0).floor() as i64;
        // a slot begun yesterday may still be going on
        (today - 1..=today + 7).find_map(|d| {
            let wd = (d + 3).rem_euclid(7); // 1970-01-01 was a Thursday
            let a = d as f64 * 86_400.0 + self.start as f64 * 60.0;
            let b = a + self.len as f64 * 60.0;
            (self.days >> wd & 1 == 1 && b > t).then_some((a, b))
        })
    }

    fn line(&self) -> String {
        let name: String = self.name.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            if self.on { "on" } else { "off" },
            days_text(self.days),
            time_text(self.start),
            self.len,
            self.hz as f64 / 1000.0,
            self.demod,
            if self.once { "once" } else { "weekly" },
            name.trim()
        )
    }

    fn parse(l: &str) -> Option<Entry> {
        let f: Vec<&str> = l.splitn(8, '\t').map(str::trim).collect();
        let [on, days, start, len, khz, demod, once, name] = f[..] else { return None };
        let e = Entry {
            on: on == "on",
            days: parse_days(days)?,
            start: parse_time(start)?,
            len: len.parse().ok()?,
            hz: (khz.parse::<f64>().ok()? * 1000.0).round() as u64,
            demod: demod.to_ascii_uppercase(),
            once: once == "once",
            name: name.into(),
        };
        e.check().is_ok().then_some(e)
    }

    /// For the log and the list: "Radio X, 9650 kHz AM".
    pub fn title(&self) -> String {
        let f = format!("{} kHz {}", self.hz as f64 / 1000.0, self.demod);
        if self.name.trim().is_empty() { f } else { format!("{}, {f}", self.name.trim()) }
    }
}

/// The settings a slot changes, as they were.
#[derive(Clone, Debug, PartialEq)]
struct Before {
    mode: String,
    freq: String,
    demod: String,
    running: bool,
    recording: bool,
    /// Where the radio really was, by CAT.
    radio_hz: Option<u64>,
}

impl Before {
    fn text(&self) -> String {
        let r = self.radio_hz.unwrap_or(0);
        format!("{}|{}|{}|{}", self.mode, self.freq, self.demod, r)
    }
}

struct Running {
    entry: Entry,
    start: f64,
    end: f64,
    before: Before,
    /// Tuned and recording; until then, when to try (again).
    begun: bool,
    retry: f64,
}

#[derive(Default)]
pub struct Schedule {
    path: Option<PathBuf>,
    pub entries: Vec<Entry>,
    now: Option<Running>,
    /// A slot the operator left or that was finished early: not to be started again.
    done: Option<(Entry, f64)>,
    /// Told once that a slot is waiting for a message to go out.
    held: Option<f64>,
}

impl Schedule {
    pub fn open(path: &Path) -> Schedule {
        let entries = std::fs::read_to_string(path)
            .map(|s| s.lines().filter_map(Entry::parse).collect())
            .unwrap_or_default();
        Schedule { path: Some(path.into()), entries, ..Schedule::default() }
    }

    pub fn save(&self) -> Result<(), String> {
        let Some(p) = &self.path else { return Ok(()) };
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let s: String = self.entries.iter().map(Entry::line).collect();
        std::fs::write(p, s).map_err(|e| format!("the schedule was not saved: {e}"))
    }

    /// The slot going on: what it is, and when it ends.
    pub fn running(&self) -> Option<(&Entry, f64)> {
        self.now.as_ref().map(|r| (&r.entry, r.end))
    }

    /// The next slot to come after `t`.
    pub fn next(&self, t: f64) -> Option<(&Entry, f64)> {
        self.entries
            .iter()
            .filter(|e| e.on)
            .filter_map(|e| {
                let (a, b) = e.slot(t)?;
                let a = if a > t { a } else { e.slot(b)?.0 };
                Some((e, a))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
    }

    /// The slot that should be going on at `t`: of several, the one that started first.
    fn due(&self, t: f64) -> Option<(Entry, f64, f64)> {
        self.entries
            .iter()
            .filter(|e| e.on)
            .filter_map(|e| e.slot(t).map(|(a, b)| (e.clone(), a, b)))
            .filter(|(e, a, _)| *a <= t && self.done.as_ref() != Some(&(e.clone(), *a)))
            .min_by(|a, b| a.1.total_cmp(&b.1))
    }
}

impl Session {
    /// Start, end and carry on scheduled slots; called often, with the time.
    pub fn schedule_poll(&mut self, t: f64) {
        if let Some(r) = &self.sched.now {
            // the operator took over: another mode or frequency
            let own = self.mode() == Mode::Swl
                && self.cfg.get("freq", "") == r.entry.hz.to_string()
                && self.swl_demod() == r.entry.demod;
            if !own {
                self.schedule_leave();
                return;
            }
            // or pressed Stop: nothing more to record, and the radio stays stopped
            if r.begun && self.engine.is_none() && !self.restart {
                self.schedule_end(false);
                return;
            }
            if t >= r.end || t < r.start - 60.0 {
                self.schedule_end(true);
            } else if !r.begun && t >= r.retry {
                self.schedule_begin(t);
            }
            return;
        }
        let Some((entry, start, end)) = self.sched.due(t) else {
            self.sched.held = None;
            return;
        };
        if self.schedule_must_wait(t) {
            if self.sched.held.is_none() {
                self.sched.held = Some(t);
                self.note(&format!("schedule: {} waits for what is being sent", entry.title()));
            }
            return;
        }
        self.sched.held = None;
        let before = Before {
            mode: self.cfg.get("mode", "FT8"),
            freq: self.cfg.get("freq", ""),
            demod: self.cfg.get("swl_demod", "AM"),
            running: self.engine.is_some(),
            recording: self.rec.is_some(),
            radio_hz: None,
        };
        self.stop_rec();
        if self.engine.is_some() {
            self.stop();
        }
        let before = Before { radio_hz: self.schedule_radio_hz(), ..before };
        self.note(&format!("schedule: {} until {} UTC", entry.title(), &utc_text(end).1[..5]));
        self.cfg.set("mode", "SWL");
        self.cfg.set("freq", entry.hz);
        self.cfg.set("swl_demod", &entry.demod);
        // so that a crash or power cut does not leave the station in SWL
        self.cfg.set("sched_back", before.text());
        self.cfg.save();
        self.sched.now = Some(Running { entry, start, end, before, begun: false, retry: 0.0 });
        self.schedule_begin(t);
    }

    /// A transmission or a message in several parts is not cut off, nor a Winlink contact on
    /// the radio.
    fn schedule_must_wait(&self, t: f64) -> bool {
        if self.transmitting || self.mail.on_radio() {
            return true;
        }
        let Some(sh) = &self.shared else { return false };
        let g = sh.lock().unwrap();
        // a CQ repeating until halted would hold it up for ever, so that does not count
        let sending = g.tx.as_ref().is_some_and(|x| !x.repeat) || !g.queue.is_empty();
        g.transmitting || (sending && self.sched.held.is_none_or(|h| t - h < HOLD_S))
    }

    fn schedule_cat(&self) -> Option<Result<Cat, String>> {
        let (proto, baud) = cat_settings(&self.cfg).filter(|_| self.replay.is_empty())?;
        let port = match self.cfg.get("ptt_port", "") {
            p if !p.trim().is_empty() => Ok(p),
            _ => crate::ptt::serial::guess_port(),
        };
        Some(port.and_then(|p| Cat::open(&p, proto, baud)))
    }

    fn schedule_radio_hz(&self) -> Option<u64> {
        self.schedule_cat()?.ok()?.read_freq().ok()
    }

    /// Tune and start recording; if the radio does not answer, try again a little later, as a
    /// recording of the wrong frequency is worth nothing.
    fn schedule_begin(&mut self, t: f64) {
        let Some(r) = &self.sched.now else { return };
        let (hz, name) = (r.entry.hz, r.entry.name.clone());
        let has_cat = cat_settings(&self.cfg).is_some() && self.replay.is_empty();
        if has_cat {
            if !self.cat_tune_to(hz, self.cat_mode()) {
                if let Some(r) = &mut self.sched.now {
                    r.retry = t + RETRY_S;
                }
                return;
            }
        } else if self.replay.is_empty() {
            self.note("schedule: no CAT here, so tune the radio by hand");
        }
        let safe: String = name
            .trim()
            .chars()
            .map(|c| if c.is_alphanumeric() || c == '-' { c } else { '-' })
            .take(40)
            .collect();
        let what = format!("SWL-{}{}{safe}", self.swl_demod(), if safe.is_empty() { "" } else { "_" });
        self.start_rec(Some(crate::rec::path_in(&self.rec_folder(), t, Some(hz), &what)));
        if let Some(r) = &mut self.sched.now {
            r.begun = true;
        }
        self.restart = true;
    }

    /// The operator chose something else during a slot: that stands, and the slot is over.
    fn schedule_leave(&mut self) {
        let Some(r) = self.sched.now.take() else { return };
        self.stop_rec();
        self.cfg.set("sched_back", "");
        // the demodulation is the slot's unless it is what was changed
        if self.cfg.get("swl_demod", "AM") == r.entry.demod {
            self.cfg.set("swl_demod", &r.before.demod);
        }
        self.cfg.save();
        self.note("schedule: you changed the mode or frequency, so the slot ends here");
        self.sched.done = Some((r.entry, r.start));
    }

    /// End the slot going on before its time, and go back.
    pub fn schedule_stop(&mut self) {
        self.schedule_end(true);
    }

    fn schedule_end(&mut self, resume: bool) {
        let Some(r) = self.sched.now.take() else { return };
        self.stop_rec();
        if self.engine.is_some() {
            self.stop();
        }
        if r.entry.once {
            if let Some(e) = self.sched.entries.iter_mut().find(|e| **e == r.entry) {
                e.on = false;
            }
            if let Err(e) = self.sched.save() {
                self.note(&e);
            }
        }
        self.sched.done = Some((r.entry, r.start));
        let b = r.before;
        self.cfg.set("mode", &b.mode);
        self.cfg.set("freq", &b.freq);
        self.cfg.set("swl_demod", &b.demod);
        self.cfg.set("sched_back", "");
        self.cfg.save();
        // the radio goes back to where it really was, which may not be the dial shown here
        if let Some(hz) = b.radio_hz {
            self.cat_tune_to(hz, self.cat_mode());
        }
        self.restart = resume && b.running;
        self.note(&format!("schedule: slot over, back to {}", self.mode().name()));
        if b.recording && self.restart {
            self.start_rec(None);
        }
    }

    /// After a crash during a slot: put the mode and frequency back as they were.
    pub(crate) fn schedule_recover(&mut self) {
        let was = self.cfg.get("sched_back", "");
        let f: Vec<&str> = was.split('|').collect();
        if let [mode, freq, demod, _] = f[..] {
            self.cfg.set("mode", mode);
            self.cfg.set("freq", freq);
            self.cfg.set("swl_demod", demod);
            self.cfg.set("sched_back", "");
            self.cfg.save();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 2026-12-26, a Saturday, 00:00 UTC
    const SAT: f64 = 1_798_243_200.0;
    const H: f64 = 3600.0;

    fn entry(days: &str, start: &str, len: u32) -> Entry {
        Entry {
            days: parse_days(days).unwrap(),
            start: parse_time(start).unwrap(),
            len,
            hz: 9_650_000,
            name: "Radio X".into(),
            ..Entry::default()
        }
    }

    #[test]
    fn times_and_days_as_typed() {
        for (s, m) in [("23:30", 1410), ("2330", 1410), ("930", 570), ("0:05z", 5), ("0000", 0)] {
            assert_eq!(parse_time(s), Some(m), "{s}");
        }
        for s in ["", "24:00", "12:60", "12", "1:2:3", "+1:00", "é30", "12345"] {
            assert_eq!(parse_time(s), None, "{s}");
        }
        assert_eq!(parse_days("weekends"), parse_days("-----SS"));
        assert_eq!(days_text(parse_days("mt--f--").unwrap()), "MT--F--");
        assert_eq!(parse_days("MTW"), None);
    }

    #[test]
    fn slots_by_day_and_over_midnight() {
        let e = entry("-----S-", "23:30", 60);
        assert_eq!(utc_text(SAT).0, "2026-12-26");
        let a = SAT + 23.5 * H;
        assert_eq!(e.slot(SAT), Some((a, a + H)));
        // still going on, on Sunday
        assert_eq!(e.slot(SAT + 24.0 * H), Some((a, a + H)));
        // over: next week
        assert_eq!(e.slot(a + H), Some((a + 7.0 * 24.0 * H, a + 7.0 * 24.0 * H + H)));
        assert_eq!(Entry { len: 0, ..e.clone() }.slot(SAT), None);
        assert_eq!(Entry { days: 0, ..e }.slot(SAT), None);
    }

    #[test]
    fn what_is_due_and_what_is_next() {
        let (a, b) = (entry("daily", "10:00", 60), entry("daily", "10:30", 60));
        let mut s = Schedule { entries: vec![b.clone(), a.clone()], ..Schedule::default() };
        assert_eq!(s.due(SAT + 9.9 * H), None);
        assert_eq!(s.due(SAT + 10.6 * H).unwrap().0, a, "the first to start");
        s.done = Some((a.clone(), SAT + 10.0 * H));
        assert_eq!(s.due(SAT + 10.6 * H).unwrap().0, b);
        assert_eq!(s.next(SAT + 10.1 * H).unwrap(), (&b, SAT + 10.5 * H));
        assert_eq!(s.next(SAT + 10.7 * H).unwrap(), (&a, SAT + 34.0 * H));
        s.entries.iter_mut().for_each(|e| e.on = false);
        assert!(s.due(SAT + 10.6 * H).is_none() && s.next(SAT).is_none());
    }

    #[test]
    fn the_file() {
        let p = std::env::temp_dir().join(format!("dispatch-sched-{}.txt", std::process::id()));
        let mut e = entry("MTWTF--", "04:00", 45);
        e.hz = 6_070_500;
        e.once = true;
        let s = Schedule { path: Some(p.clone()), entries: vec![e, entry("daily", "1200", 5)], ..Schedule::default() };
        s.save().unwrap();
        assert_eq!(Schedule::open(&p).entries, s.entries);
        std::fs::write(&p, "rubbish\n\non\tMTWTFSS\t25:00\t1\t1\tAM\tonce\tx\n").unwrap();
        assert!(Schedule::open(&p).entries.is_empty());
        let _ = std::fs::remove_file(&p);
    }
}
