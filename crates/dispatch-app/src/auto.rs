// SPDX-License-Identifier: GPL-3.0-or-later
//! Automatic operation: what to send without the operator, by mode.
//!
//! - JS8: JS8Call's automatic replies (mainwindow.cpp processCommandActivity): SNR?, GRID?,
//!   INFO?, STATUS?, HEARING?, MSG and MSG TO: (stored, answered ACK), QUERY MSGS (YES MSG ID n /
//!   NO), QUERY MSG n (the stored text), AGN?, and heartbeat acknowledgements. Queries to
//!   @ALLCALL get no reply (as JS8Call), queries to one of our groups do.
//! - FT8: auto-sequencing as WSJT-X: answer the next step of a QSO with the station we are
//!   working, or the strongest station answering our CQ.
//!
//! Replies to interrogation are allowed unattended (97.221(c), SPEC.md 2.6) because a JS8
//! signal is 50 Hz wide; everything else here assumes a control operator is present. All of it
//! is off unless the operator turns it on.

use crate::inbox::{Inbox, State};
use crate::js8msg::Js8Msg;
use crate::op::{ft8_reply, is_even_in, Heard, TxRequest};
use std::collections::HashMap;

/// The same station is not answered for the same command more often than this, s.
const REPLY_HOLDOFF_S: f64 = 120.0;
/// Heartbeats (ours to acknowledge) from one station, at most one reply per this, s.
const HB_HOLDOFF_S: f64 = 900.0;

fn base(call: &str) -> String {
    call.split('/')
        .max_by_key(|p| p.len())
        .unwrap_or(call)
        .to_ascii_uppercase()
}

fn snr_text(snr: f64) -> String {
    let s = snr.round().clamp(-60.0, 60.0) as i32;
    if s < 0 {
        format!("-{:02}", -s)
    } else {
        format!("+{s:02}")
    }
}

/// What JS8 automatic replies need to know about this station.
pub struct Js8Station<'a> {
    pub me: &'a str,
    pub grid: &'a str,
    pub info: &'a str,
    pub status: &'a str,
    pub groups: &'a [String],
    /// Acknowledge heartbeats (JS8Call's HB network).
    pub hb_net: bool,
    /// Our last transmission, for AGN?.
    pub last_tx: &'a str,
}

#[derive(Default)]
pub struct Js8Auto {
    /// Stations heard, newest last: (call, UTC).
    pub heard: Vec<(String, f64)>,
    replied: HashMap<(String, String), f64>,
}

impl Js8Auto {
    pub fn new() -> Js8Auto {
        Js8Auto::default()
    }

    pub fn note_heard(&mut self, call: &str, t: f64) {
        self.heard.retain(|(c, _)| c != call);
        self.heard.push((call.to_string(), t));
        if self.heard.len() > 200 {
            self.heard.remove(0);
        }
    }

    fn holdoff(&mut self, from: &str, what: &str, now: f64, secs: f64) -> bool {
        let k = (from.to_string(), what.to_string());
        if let Some(&t) = self.replied.get(&k) {
            if now - t < secs {
                return true;
            }
        }
        self.replied.insert(k, now);
        false
    }

    /// Store messages left with us. Returns the ACK to send (whether or not automatic replies
    /// are on, the message is kept; the caller decides whether to send the ACK).
    pub fn store(&mut self, m: &Js8Msg, st: &Js8Station, inbox: &mut Inbox) -> Option<String> {
        if !m.ok || m.from == st.me || m.to.as_deref() != Some(st.me) {
            return None;
        }
        match m.cmd.as_str() {
            " MSG" if !m.text.is_empty() => {
                inbox.store(m.t, "JS8", &m.from, st.me, &m.text);
                Some(format!("{} ACK", m.from))
            }
            " MSG TO:" => {
                let (to, text) = m.text.split_once(' ')?;
                if text.trim().is_empty() {
                    return None;
                }
                inbox.store(m.t, "JS8", &m.from, to, text.trim());
                Some(format!("{} ACK", m.from))
            }
            _ => None,
        }
    }

    /// The automatic reply to a complete message, if any. `now` is UTC.
    pub fn reply(
        &mut self,
        m: &Js8Msg,
        st: &Js8Station,
        inbox: &mut Inbox,
        now: f64,
    ) -> Option<String> {
        if !m.ok || m.from == st.me {
            return None;
        }
        let to = m.to.clone().unwrap_or_default();
        let all = to == "@ALLCALL";
        let group = to.starts_with('@') && st.groups.contains(&to);
        let direct = base(&to) == base(st.me);
        if m.heartbeat {
            if !st.hb_net || self.holdoff(&m.from, "HB", now, HB_HOLDOFF_S) {
                return None;
            }
            let extra = inbox
                .waiting_for(&m.from)
                .first()
                .map(|w| format!(" MSG ID {}", w.id))
                .unwrap_or_default();
            return Some(format!(
                "{} HEARTBEAT SNR {}{extra}",
                m.from,
                snr_text(m.snr_db)
            ));
        }
        if !(direct || group || all) {
            return None;
        }
        let from = m.from.as_str();
        let cmd = m.cmd.as_str();
        // stored messages are answered (ACK) even when the same station sends several
        if matches!(cmd, " MSG" | " MSG TO:") {
            return if direct {
                self.store(m, st, inbox)
            } else {
                None
            };
        }
        if self.holdoff(from, cmd, now, REPLY_HOLDOFF_S) {
            return None;
        }
        let r = match cmd {
            " SNR?" | "?" if !all => format!("{from} SNR {}", snr_text(m.snr_db)),
            " GRID?" if !all && !st.grid.is_empty() => format!("{from} GRID {}", st.grid),
            " INFO?" if !all && !st.info.is_empty() => format!("{from} INFO {}", st.info),
            " STATUS?" if !all && !st.status.is_empty() => format!("{from} STATUS {}", st.status),
            " HEARING?" if !all => {
                let calls: Vec<&str> = self
                    .heard
                    .iter()
                    .rev()
                    .map(|(c, _)| c.as_str())
                    .filter(|c| *c != from && *c != st.me)
                    .take(4)
                    .collect();
                format!("{from} HEARING {}", calls.join(" "))
                    .trim_end()
                    .to_string()
            }
            " AGN?" if direct && !st.last_tx.is_empty() => st.last_tx.trim().to_string(),
            " QUERY MSGS" => match inbox.waiting_for(from).first() {
                Some(w) => format!("{from} YES MSG ID {}", w.id),
                None if !all => format!("{from} NO"),
                None => return None,
            },
            " QUERY" if direct => {
                let id: u32 = m.text.strip_prefix("MSG ")?.trim().parse().ok()?;
                let msg = inbox.get(id)?.clone();
                let group_msg = msg.to.starts_with('@');
                if msg.state != State::New || !(group_msg || base(&msg.to) == base(from)) {
                    return None;
                }
                if !group_msg {
                    inbox.set_state(id, State::Delivered);
                }
                format!("{from} MSG {} FROM {}", msg.text, msg.from)
            }
            _ => return None,
        };
        Some(r)
    }
}

/// FT8 auto-sequencing.
#[derive(Default)]
pub struct Ft8Auto {
    /// The station we are working.
    pub dx: Option<String>,
}

/// What FT8 auto-sequencing wants done after a slot's decodes.
#[derive(Debug, PartialEq)]
pub enum Ft8Step {
    /// Send this, in even periods if `even`.
    Send(TxRequest, bool),
    /// The QSO is over: stop transmitting.
    Done(String),
    Nothing,
}

impl Ft8Auto {
    /// `decodes`: one slot's FT8 decodes. `calling_cq`: our current transmission is a CQ.
    pub fn step(&mut self, decodes: &[Heard], me: &str, grid: &str, calling_cq: bool) -> Ft8Step {
        let me = me.trim().to_ascii_uppercase();
        if me.is_empty() {
            return Ft8Step::Nothing;
        }
        // messages to us, strongest first
        let mut to_me: Vec<&Heard> = decodes
            .iter()
            .filter(|h| h.text.split_whitespace().next() == Some(me.as_str()))
            .collect();
        to_me.sort_by(|a, b| b.snr_db.total_cmp(&a.snr_db));
        let pick = match &self.dx {
            Some(dx) => to_me
                .into_iter()
                .find(|h| h.text.split_whitespace().nth(1) == Some(dx.as_str())),
            None if calling_cq => to_me.into_iter().next(),
            None => None,
        };
        let Some(h) = pick else {
            return Ft8Step::Nothing;
        };
        match ft8_reply(&h.text, &me, grid, h.snr_db) {
            Some((dx, msg)) => {
                self.dx = Some(dx);
                // reports repeat until answered; the closing RR73 / 73 go once
                let repeat = !(msg.ends_with(" RR73") || msg.ends_with(" 73"));
                if !repeat && msg.ends_with(" 73") {
                    self.dx = None;
                }
                Ft8Step::Send(
                    TxRequest {
                        text: msg,
                        repeat,
                        auto: true,
                        hz: None,
                    },
                    !is_even_in(h.t, h.mode.slot_s()),
                )
            }
            None => {
                let dx = self.dx.take().unwrap_or_default();
                Ft8Step::Done(dx)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::op::Mode;

    fn msg(text: &str, snr: f64) -> Js8Msg {
        let (from, to, cmd, num, tail) = crate::js8msg::parse(text).unwrap();
        let buffered = dispatch_modes::js8::message::is_buffered(&cmd);
        let _ = buffered;
        Js8Msg {
            t: 1000.0,
            freq_hz: 1200.0,
            snr_db: snr,
            heartbeat: tail.starts_with("HEARTBEAT"),
            cq: false,
            from,
            to,
            cmd,
            num,
            text: tail,
            ok: true,
            display: text.into(),
            frames: 1,
        }
    }

    fn station<'a>(groups: &'a [String]) -> Js8Station<'a> {
        Js8Station {
            me: "KQ4TGD",
            grid: "FM16",
            info: "QRP 5W DIPOLE",
            status: "",
            groups,
            hb_net: true,
            last_tx: "W1AW SNR -05",
        }
    }

    #[test]
    fn js8call_replies() {
        let g = vec!["@TTP".to_string()];
        let st = station(&g);
        let mut a = Js8Auto::new();
        let mut ib = Inbox::open(None);
        let mut r = |t: &str| a.reply(&msg(t, -7.0), &st, &mut ib, 1000.0);
        assert_eq!(r("K1ABC: KQ4TGD SNR?").unwrap(), "K1ABC SNR -07");
        assert_eq!(r("K1ABC: KQ4TGD SNR?"), None, "held off");
        assert_eq!(r("W2XYZ: @TTP SNR?").unwrap(), "W2XYZ SNR -07");
        assert_eq!(r("W3XYZ: @ALLCALL SNR?"), None, "no replies to @ALLCALL");
        assert_eq!(r("W4XYZ: @OTHER SNR?"), None, "not our group");
        assert_eq!(r("K1ABC: KQ4TGD GRID?").unwrap(), "K1ABC GRID FM16");
        assert_eq!(
            r("K1ABC: KQ4TGD INFO?").unwrap(),
            "K1ABC INFO QRP 5W DIPOLE"
        );
        assert_eq!(r("K1ABC: KQ4TGD STATUS?"), None, "no status set");
        assert_eq!(r("K1ABC: KQ4TGD AGN?").unwrap(), "W1AW SNR -05");
        assert_eq!(r("K1ABC: KQ4TGD QUERY MSGS").unwrap(), "K1ABC NO");
        assert_eq!(r("W5XYZ: @ALLCALL QUERY MSGS"), None);
    }

    #[test]
    fn hearing_lists_recent_stations() {
        let g = vec![];
        let st = station(&g);
        let mut a = Js8Auto::new();
        for (i, c) in ["W1AW", "K1ABC", "N0CALL", "W9XYZ", "K5ZZZ"]
            .iter()
            .enumerate()
        {
            a.note_heard(c, i as f64);
        }
        let mut ib = Inbox::open(None);
        let r = a.reply(&msg("K1ABC: KQ4TGD HEARING?", 0.0), &st, &mut ib, 10.0);
        assert_eq!(r.unwrap(), "K1ABC HEARING K5ZZZ W9XYZ N0CALL W1AW");
    }

    #[test]
    fn store_and_forward() {
        let g = vec![];
        let st = station(&g);
        let mut a = Js8Auto::new();
        let mut ib = Inbox::open(None);
        // K1ABC leaves a message for W1AW with us
        let r = a.reply(
            &msg("K1ABC: KQ4TGD MSG TO: W1AW MEET AT 6", 0.0),
            &st,
            &mut ib,
            1.0,
        );
        assert_eq!(r.unwrap(), "K1ABC ACK");
        // and one for us
        let r = a.reply(
            &msg("K1ABC: KQ4TGD MSG HELLO ROBERT", 0.0),
            &st,
            &mut ib,
            2.0,
        );
        assert_eq!(r.unwrap(), "K1ABC ACK");
        assert_eq!(ib.unread("KQ4TGD"), 1);
        // W1AW asks
        let r = a.reply(&msg("W1AW: KQ4TGD QUERY MSGS", 0.0), &st, &mut ib, 3.0);
        assert_eq!(r.unwrap(), "W1AW YES MSG ID 1");
        // a heartbeat from W1AW is acknowledged with the message ID
        let r = a.reply(&msg("W1AW: @HB HEARTBEAT FN31", -3.0), &st, &mut ib, 4.0);
        assert_eq!(r.unwrap(), "W1AW HEARTBEAT SNR -03 MSG ID 1");
        // someone else cannot take it
        let r = a.reply(&msg("N0CALL: KQ4TGD QUERY MSG 1", 0.0), &st, &mut ib, 5.0);
        assert_eq!(r, None);
        let r = a.reply(&msg("W1AW: KQ4TGD QUERY MSG 1", 0.0), &st, &mut ib, 6.0);
        assert_eq!(r.unwrap(), "W1AW MSG MEET AT 6 FROM K1ABC");
        assert!(ib.waiting_for("W1AW").is_empty());
    }

    #[test]
    fn ft8_auto_sequence() {
        let h = |t: f64, text: &str, snr: f64| Heard {
            t,
            mode: Mode::Ft8,
            snr_db: snr,
            dt_s: 0.0,
            freq_hz: 1000.0,
            text: text.into(),
            itype: 0,
        };
        let mut a = Ft8Auto::default();
        // nobody for us while not calling CQ
        assert_eq!(
            a.step(
                &[h(15.0, "KQ4TGD K1ABC FN42", -5.0)],
                "KQ4TGD",
                "FM16",
                false
            ),
            Ft8Step::Nothing
        );
        // two answer our CQ: the stronger is worked, in the other period
        let s = a.step(
            &[
                h(15.0, "KQ4TGD K1ABC FN42", -15.0),
                h(15.0, "KQ4TGD W1AW FN31", -3.0),
            ],
            "KQ4TGD",
            "FM16",
            true,
        );
        match s {
            Ft8Step::Send(r, even) => {
                assert_eq!(r.text, "W1AW KQ4TGD -03");
                assert!(r.repeat && r.auto);
                assert!(even);
            }
            s => panic!("{s:?}"),
        }
        // K1ABC is ignored now
        assert_eq!(
            a.step(
                &[h(45.0, "KQ4TGD K1ABC FN42", -5.0)],
                "KQ4TGD",
                "FM16",
                false
            ),
            Ft8Step::Nothing
        );
        let s = a.step(
            &[h(45.0, "KQ4TGD W1AW R-08", -4.0)],
            "KQ4TGD",
            "FM16",
            false,
        );
        assert!(matches!(s, Ft8Step::Send(ref r, _) if r.text == "W1AW KQ4TGD RR73" && !r.repeat));
        let s = a.step(&[h(75.0, "KQ4TGD W1AW 73", -4.0)], "KQ4TGD", "FM16", false);
        assert_eq!(s, Ft8Step::Done("W1AW".into()));
        assert_eq!(a.dx, None);
    }
}
