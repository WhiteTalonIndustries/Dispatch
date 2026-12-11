// SPDX-License-Identifier: GPL-3.0-or-later
//! The station's message store: messages left for us, and messages left with us for other
//! stations (JS8Call's inbox and "MSG TO:", and Dispatch's store-and-forward, SPEC.md 8.13).
//!
//! Kept as a tab-separated text file, one message per line, so it can be read or edited by hand:
//! id, UTC time, mode, from, to, state (new/read/delivered), text.

use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub struct Stored {
    pub id: u32,
    pub t: f64,
    pub mode: String,
    pub from: String,
    pub to: String,
    pub state: State,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Not yet read (ours) or not yet delivered (someone else's).
    New,
    /// Ours, read.
    Read,
    /// Someone else's, delivered to them.
    Delivered,
}

impl State {
    fn name(self) -> &'static str {
        match self {
            State::New => "new",
            State::Read => "read",
            State::Delivered => "delivered",
        }
    }
    fn parse(s: &str) -> State {
        match s {
            "read" => State::Read,
            "delivered" => State::Delivered,
            _ => State::New,
        }
    }
}

/// The message store (in memory; saved to `path` on every change if it has one).
#[derive(Default)]
pub struct Inbox {
    path: Option<PathBuf>,
    pub msgs: Vec<Stored>,
}

fn clean(s: &str) -> String {
    s.replace(['\t', '\n', '\r'], " ")
}

impl Inbox {
    /// Open (or start) the store at `path`; `None` keeps it in memory only.
    pub fn open(path: Option<&Path>) -> Inbox {
        let mut msgs = Vec::new();
        if let Some(p) = path {
            if let Ok(s) = std::fs::read_to_string(p) {
                for l in s.lines() {
                    let f: Vec<&str> = l.splitn(7, '\t').collect();
                    if f.len() == 7 {
                        if let (Ok(id), Ok(t)) = (f[0].parse(), f[1].parse()) {
                            msgs.push(Stored {
                                id,
                                t,
                                mode: f[2].into(),
                                from: f[3].into(),
                                to: f[4].into(),
                                state: State::parse(f[5]),
                                text: f[6].into(),
                            });
                        }
                    }
                }
            }
        }
        Inbox {
            path: path.map(Path::to_path_buf),
            msgs,
        }
    }

    fn save(&self) {
        let Some(p) = &self.path else { return };
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let s: String = self
            .msgs
            .iter()
            .map(|m| {
                format!(
                    "{}\t{:.0}\t{}\t{}\t{}\t{}\t{}\n",
                    m.id,
                    m.t,
                    m.mode,
                    m.from,
                    m.to,
                    m.state.name(),
                    clean(&m.text)
                )
            })
            .collect();
        let _ = std::fs::write(p, s);
    }

    /// Store a message; returns its id.
    pub fn store(&mut self, t: f64, mode: &str, from: &str, to: &str, text: &str) -> u32 {
        let id = self.msgs.iter().map(|m| m.id).max().unwrap_or(0) + 1;
        self.msgs.push(Stored {
            id,
            t,
            mode: mode.into(),
            from: from.to_ascii_uppercase(),
            to: to.to_ascii_uppercase(),
            state: State::New,
            text: clean(text),
        });
        self.save();
        id
    }

    pub fn get(&self, id: u32) -> Option<&Stored> {
        self.msgs.iter().find(|m| m.id == id)
    }

    pub fn set_state(&mut self, id: u32, state: State) {
        if let Some(m) = self.msgs.iter_mut().find(|m| m.id == id) {
            m.state = state;
            self.save();
        }
    }

    pub fn delete(&mut self, id: u32) {
        self.msgs.retain(|m| m.id != id);
        self.save();
    }

    /// Undelivered messages held for `call` (its base callsign matches too), oldest first.
    pub fn waiting_for(&self, call: &str) -> Vec<&Stored> {
        let base = |c: &str| {
            c.split('/')
                .max_by_key(|p| p.len())
                .unwrap_or(c)
                .to_ascii_uppercase()
        };
        let want = base(call);
        self.msgs
            .iter()
            .filter(|m| m.state == State::New && base(&m.to) == want)
            .collect()
    }

    /// Messages for us that are not yet read.
    pub fn unread(&self, me: &str) -> usize {
        self.msgs
            .iter()
            .filter(|m| m.state == State::New && m.to.eq_ignore_ascii_case(me))
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_find_deliver_and_reload() {
        let dir = std::env::temp_dir().join(format!("dispatch-inbox-{}", std::process::id()));
        let p = dir.join("inbox.txt");
        let mut ib = Inbox::open(Some(&p));
        let a = ib.store(100.0, "JS8", "K1ABC", "W1AW", "PICK UP\\tAT 6");
        let b = ib.store(200.0, "JS8", "K1ABC", "KQ4TGD", "HELLO");
        assert_eq!(ib.waiting_for("W1AW/P").len(), 1);
        assert_eq!(ib.unread("KQ4TGD"), 1);
        ib.set_state(a, State::Delivered);
        assert!(ib.waiting_for("W1AW").is_empty());
        let ib2 = Inbox::open(Some(&p));
        assert_eq!(ib2.msgs.len(), 2);
        assert_eq!(ib2.get(a).unwrap().state, State::Delivered);
        assert_eq!(ib2.get(b).unwrap().text, "HELLO");
        let _ = std::fs::remove_dir_all(dir);
    }
}
