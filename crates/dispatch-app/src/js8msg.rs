// SPDX-License-Identifier: GPL-3.0-or-later
//! JS8 frames put back together into messages, as JS8Call does: the frames of one transmission
//! arrive in consecutive slots at about the same audio frequency, the first and last marked.
//! A complete message is parsed into sender, addressee, command and text, and a buffered
//! command's checksum is checked (JS8Call drops messages that fail it).

use crate::op::Heard;
use dispatch_modes::js8::message::{
    check_buffered, is_buffered, is_target, parse_command, TYPE_FIRST, TYPE_LAST,
};

/// A complete JS8 message.
#[derive(Clone, Debug, PartialEq)]
pub struct Js8Msg {
    /// UTC start of the slot of its last frame.
    pub t: f64,
    pub freq_hz: f64,
    /// SNR of its first frame.
    pub snr_db: f64,
    pub from: String,
    /// A callsign or group, if it was addressed.
    pub to: Option<String>,
    /// Directed command as JS8Call names it (" SNR?", " MSG", ...); " " for plain text to a
    /// station; empty for a heartbeat, CQ or undirected text.
    pub cmd: String,
    pub num: Option<i32>,
    /// Text after the command, checksum removed.
    pub text: String,
    /// False if a buffered command's checksum failed.
    pub ok: bool,
    pub heartbeat: bool,
    pub cq: bool,
    /// The whole message as JS8Call shows it.
    pub display: String,
    /// Number of frames.
    pub frames: usize,
}

/// A message's parts: from, to, command, number, text.
pub type Parts = (String, Option<String>, String, Option<i32>, String);

/// Parse a message's joined text ("FROM: TO CMD text").
pub fn parse(text: &str) -> Option<Parts> {
    let (from, rest) = text.split_once(':')?;
    let from = from.trim().to_string();
    if from.is_empty() || from.contains(' ') {
        return None;
    }
    let rest = rest.trim_start();
    let (first, after) = rest.split_once(' ').unwrap_or((rest, ""));
    if !is_target(first) {
        return Some((from, None, String::new(), None, rest.trim().to_string()));
    }
    let (cmd, num, tail) = parse_command(after);
    Some((
        from,
        Some(first.to_string()),
        cmd.to_string(),
        num,
        tail.to_string(),
    ))
}

/// Collects frames by frequency.
#[derive(Default)]
pub struct Assembler {
    open: Vec<(f64, Vec<Heard>)>,
}

/// Frames within this many Hz belong to the same transmission.
const NEAR_HZ: f64 = 10.0;

impl Assembler {
    pub fn new() -> Assembler {
        Assembler::default()
    }

    /// Add a decoded JS8 frame; returns the message it completes, if any.
    pub fn push(&mut self, h: &Heard) -> Option<Js8Msg> {
        let near = |f: f64| (f - h.freq_hz).abs() < NEAR_HZ;
        if h.itype & TYPE_FIRST != 0 {
            self.open.retain(|(f, _)| !near(*f));
            if h.itype & TYPE_LAST != 0 {
                return finish(vec![h.clone()]);
            }
            self.open.push((h.freq_hz, vec![h.clone()]));
            return None;
        }
        let i = self.open.iter().position(|(f, _)| near(*f))?;
        self.open[i].1.push(h.clone());
        if h.itype & TYPE_LAST != 0 {
            let (_, frames) = self.open.remove(i);
            return finish(frames);
        }
        None
    }

    /// Is a message from/to someone in progress at about this frequency? (For continuation
    /// frames, which carry only text.)
    pub fn open_first(&self, freq_hz: f64) -> Option<&Heard> {
        self.open
            .iter()
            .find(|(f, _)| (f - freq_hz).abs() < NEAR_HZ)
            .and_then(|(_, v)| v.first())
    }
}

fn finish(frames: Vec<Heard>) -> Option<Js8Msg> {
    use dispatch_modes::js8::message::TYPE_DATA;
    let first = frames.first()?.clone();
    let last = frames.last()?.clone();
    // header frames (directed, compound, heartbeat) name the stations and the command; data
    // frames carry the text
    let mut head: String = frames
        .iter()
        .filter(|f| f.itype & TYPE_DATA == 0)
        .map(|f| f.text.as_str())
        .collect();
    let data: String = frames
        .iter()
        .filter(|f| f.itype & TYPE_DATA != 0)
        .map(|f| f.text.as_str())
        .collect();
    // a compound first frame reads "CALL:"; JS8Call shows "CALL: ..."
    if let Some(p) = head.find(':') {
        if !head[p + 1..].starts_with(' ') {
            head.insert(p + 1, ' ');
        }
    }
    let (from, to, cmd, num, tail) = parse(head.trim_end())?;
    let joined = format!("{tail}{data}");
    let heartbeat = (to.as_deref() == Some("@HB") || to.is_none())
        && joined.trim_start().starts_with(if to.is_none() {
            "@HB HEARTBEAT"
        } else {
            "HEARTBEAT"
        })
        || (to.as_deref() == Some("@HB") && cmd.trim() == "HEARTBEAT");
    let cq = to.as_deref() == Some("@ALLCALL") && joined.trim_start().starts_with("CQ")
        || to.is_none() && joined.trim_start().starts_with("@ALLCALL CQ");
    let head_text = format!(
        "{from}: {}{}{}",
        to.as_deref().unwrap_or(""),
        cmd.trim_end(),
        num.map(|n| format!(" {n:+03}")).unwrap_or_default()
    );
    let (ok, text) = if is_buffered(&cmd) && !data.trim().is_empty() {
        match check_buffered(&cmd, &data) {
            Some(b) => (true, b),
            None => (false, data.trim().to_string()),
        }
    } else {
        (true, joined.trim().to_string())
    };
    let display = if to.is_none() {
        format!("{from}: {text}")
    } else if text.is_empty() {
        head_text
    } else {
        format!("{head_text} {text}")
    } + if ok { "" } else { "  [checksum failed]" };
    Some(Js8Msg {
        t: last.t,
        freq_hz: first.freq_hz,
        snr_db: first.snr_db,
        from,
        to,
        cmd,
        num,
        text,
        ok,
        heartbeat,
        cq,
        display,
        frames: frames.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::op::Mode;
    use dispatch_modes::js8::message::{build, unpack};

    fn frames(call: &str, text: &str) -> Vec<Heard> {
        build(call, "FM16", text)
            .unwrap()
            .into_iter()
            .enumerate()
            .map(|(i, (f, t))| Heard {
                t: 15.0 * i as f64,
                mode: Mode::Js8,
                snr_db: -5.0,
                dt_s: 0.0,
                freq_hz: 1200.0 + i as f64,
                text: unpack(&f, t).unwrap(),
                itype: t,
            })
            .collect()
    }

    fn assemble(call: &str, text: &str) -> Js8Msg {
        let mut a = Assembler::new();
        let mut out = None;
        for h in frames(call, text) {
            if let Some(m) = a.push(&h) {
                out = Some(m);
            }
        }
        out.expect("a message")
    }

    #[test]
    fn messages_come_back_whole() {
        let m = assemble("K1ABC", "KQ4TGD SNR?");
        assert_eq!(
            (m.from.as_str(), m.to.as_deref(), m.cmd.as_str()),
            ("K1ABC", Some("KQ4TGD"), " SNR?")
        );
        let m = assemble("K1ABC", "KQ4TGD MSG MEET AT 8 ON THE NET");
        assert!(m.ok);
        assert_eq!(m.cmd, " MSG");
        assert_eq!(m.text, "MEET AT 8 ON THE NET");
        assert_eq!(m.display, "K1ABC: KQ4TGD MSG MEET AT 8 ON THE NET");
        let m = assemble("K1ABC", "KQ4TGD MSG TO:W1AW PICK UP AT 6");
        assert_eq!(
            (m.cmd.as_str(), m.text.as_str()),
            (" MSG TO:", "W1AW PICK UP AT 6")
        );
        let m = assemble("K1ABC", "KQ4TGD QUERY MSG 3");
        assert_eq!((m.cmd.as_str(), m.text.as_str()), (" QUERY", "MSG 3"));
        let m = assemble("K1ABC", "@TTP SNR?");
        assert_eq!((m.to.as_deref(), m.cmd.as_str()), (Some("@TTP"), " SNR?"));
        let m = assemble("K1ABC", "KQ4TGD SNR -07");
        assert_eq!((m.cmd.as_str(), m.num), (" SNR", Some(-7)));
        let m = assemble("K1ABC", "HB");
        assert!(m.heartbeat, "{m:?}");
        let m = assemble("K1ABC", "CQ CQ CQ");
        assert!(m.cq, "{m:?}");
        let m = assemble("K1ABC", "KQ4TGD HOW ARE YOU TODAY");
        assert_eq!(
            (m.cmd.as_str(), m.text.as_str()),
            (" ", "HOW ARE YOU TODAY")
        );
    }

    #[test]
    fn a_bad_checksum_is_flagged() {
        let mut f = frames("K1ABC", "KQ4TGD MSG HELLO THERE");
        for h in f.iter_mut().skip(1) {
            h.text = h.text.replace('E', "F");
        }
        let mut a = Assembler::new();
        let m = f.iter().filter_map(|h| a.push(h)).last().unwrap();
        assert!(!m.ok);
    }
}
