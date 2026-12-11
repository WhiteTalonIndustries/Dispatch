//! ALE procedure (spec 8.5): slot-driven state machines for the sending and the receiving station.
//!
//! Both machines are pure: the application tells them what was heard in a slot and they say
//! what to transmit. Slots are 30 s of UTC (spec 8.1); short frames go in sub-slot A (0.5 s) or
//! B (15.5 s), DATA frames at 0.5 s.
//!
//! Sender, once per slot:  `let plan = s.plan();` transmit `plan.tx`, then if `plan.listen_b`
//! decode sub-slot B and call `s.heard(&frames)`.
//!
//! Responder, once per slot: decode sub-slot A short frames and the DATA observation of the
//! slot, call `r.slot(&shorts, obs)`, and transmit the returned reply in sub-slot B.

use crate::frame::{body_bits, build_payload, parse_payload, Header, Payload};
use crate::ident;
use crate::rx::Observation;
use crate::short::{FrameType, Info, Priority, ShortDecoded, ShortFrame};
use crate::textcodec::{self, Model};

pub const CALL_TRIES: u32 = 5;
pub const POLL_TRIES: u32 = 8;
pub const MAX_SLOTS: u32 = 40;
pub const MAX_PARTS: usize = 8;
/// A responder drops a link after this many slots with nothing heard from it.
pub const IDLE_SLOTS: u32 = 12;

/// Build the DATA payloads (560 bits each) of an addressed message, chained per spec 5.7.
pub fn data_parts(
    text: &str,
    m: &Model,
    from: &str,
    to: &str,
    link: u8,
    business: bool,
) -> Result<Vec<Vec<u8>>, String> {
    let parts = textcodec::split_message(text, m, body_bits(true), MAX_PARTS)?;
    let n = parts.len();
    parts
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let body = textcodec::encode_text(t, m).map_err(|e| format!("{:?}", e))?;
            let h = Header {
                ftype: 0,
                version: 0,
                profile: business as u8,
                more: (i + 1 < n) as u8,
                part: i as u8,
                link,
            };
            build_payload(&h, from, Some(to), &body).map_err(|e| format!("{:?}", e))
        })
        .collect()
}

/// Sub-slot of a short frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubSlot {
    A,
    B,
}

/// What to transmit in a slot.
#[derive(Clone, Debug, PartialEq)]
pub enum Tx {
    Nothing,
    Short(SubSlot, ShortFrame),
    Data(Vec<u8>), // 560-bit payload, sent at 0.5 s
}

#[derive(Clone, Debug, PartialEq)]
pub struct SlotPlan {
    pub tx: Tx,
    pub listen_b: bool, // decode sub-slot B and pass the frames to `heard`
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Delivered,
    NoAnswer, // no RESP after CALL_TRIES
    NoAck,    // no ACK after POLL_TRIES
    TimedOut, // MAX_SLOTS reached
}

#[derive(Clone, Debug, PartialEq)]
enum SState {
    Calling(u32),
    Round(Vec<usize>, usize),
    Polling(u32),
    Terminating,
    Done(Outcome),
}

/// The sending station (spec 8.5).
pub struct Sender {
    me: u32,
    peer: u32,
    link: u8,
    business: bool,
    priority: Priority,
    parts: Vec<Vec<u8>>,
    held: u8,
    state: SState,
    slots: u32,
    peer_snr: Option<i8>,
}

impl Sender {
    /// `parts` are the DATA payloads (see `data_parts`), at most 8, carrying `link`.
    pub fn new(
        me: u32,
        peer: u32,
        link: u8,
        business: bool,
        priority: Priority,
        parts: Vec<Vec<u8>>,
    ) -> Sender {
        assert!(!parts.is_empty() && parts.len() <= MAX_PARTS);
        assert!((1..64).contains(&link));
        Sender {
            me,
            peer,
            link,
            business,
            priority,
            parts,
            held: 0,
            state: SState::Calling(0),
            slots: 0,
            peer_snr: None,
        }
    }

    pub fn outcome(&self) -> Option<Outcome> {
        match self.state {
            SState::Done(o) => Some(o),
            _ => None,
        }
    }

    /// Parts the peer has acknowledged (bit k = part k).
    pub fn acknowledged(&self) -> u8 {
        self.held
    }

    /// SNR the peer last reported (dB in 2500 Hz).
    pub fn peer_snr(&self) -> Option<i8> {
        self.peer_snr
    }

    pub fn slots_used(&self) -> u32 {
        self.slots
    }

    fn short(&self, t: FrameType, info: Info) -> ShortFrame {
        ShortFrame::new(t, self.business, self.link, self.me, self.peer, info)
    }

    fn all(&self) -> u8 {
        ((1u16 << self.parts.len()) - 1) as u8
    }

    fn missing(&self) -> Vec<usize> {
        (0..self.parts.len())
            .filter(|&k| self.held >> k & 1 == 0)
            .collect()
    }

    /// What to send in the coming slot. Call exactly once per slot.
    pub fn plan(&mut self) -> SlotPlan {
        let idle = SlotPlan {
            tx: Tx::Nothing,
            listen_b: false,
        };
        if matches!(self.state, SState::Done(_)) {
            return idle;
        }
        if self.slots >= MAX_SLOTS {
            self.state = SState::Done(Outcome::TimedOut);
            return idle;
        }
        self.slots += 1;
        match self.state.clone() {
            SState::Calling(_) => SlotPlan {
                tx: Tx::Short(
                    SubSlot::A,
                    self.short(
                        FrameType::Call,
                        Info::Call {
                            parts: self.parts.len() as u8,
                            priority: self.priority,
                        },
                    ),
                ),
                listen_b: true,
            },
            SState::Round(q, i) => {
                let p = self.parts[q[i]].clone();
                self.state = if i + 1 < q.len() {
                    SState::Round(q, i + 1)
                } else {
                    SState::Polling(0)
                };
                SlotPlan {
                    tx: Tx::Data(p),
                    listen_b: false,
                }
            }
            SState::Polling(_) => SlotPlan {
                tx: Tx::Short(SubSlot::A, self.short(FrameType::Poll, Info::None)),
                listen_b: true,
            },
            SState::Terminating => {
                self.state = SState::Done(Outcome::Delivered);
                SlotPlan {
                    tx: Tx::Short(SubSlot::A, self.short(FrameType::Term, Info::None)),
                    listen_b: false,
                }
            }
            SState::Done(_) => idle,
        }
    }

    fn reply<'a>(&self, frames: &'a [ShortFrame], t: FrameType) -> Option<&'a ShortFrame> {
        frames
            .iter()
            .find(|f| f.ftype == t && f.from == self.peer && f.to == self.me && f.link == self.link)
    }

    /// Short frames decoded in sub-slot B of the slot just planned (empty if none).
    pub fn heard(&mut self, frames: &[ShortFrame]) {
        match self.state {
            SState::Calling(n) => match self.reply(frames, FrameType::Resp).map(|f| f.info()) {
                Some(Info::Resp { snr_db, accept }) => {
                    self.peer_snr = Some(snr_db);
                    self.state = if accept {
                        SState::Round(self.missing(), 0)
                    } else {
                        SState::Done(Outcome::NoAnswer)
                    };
                }
                _ if n + 1 >= CALL_TRIES => self.state = SState::Done(Outcome::NoAnswer),
                _ => self.state = SState::Calling(n + 1),
            },
            SState::Polling(n) => match self.reply(frames, FrameType::Ack).map(|f| f.info()) {
                Some(Info::Ack { bitmap, snr_db }) => {
                    self.peer_snr = Some(snr_db);
                    self.held |= bitmap & self.all();
                    self.state = if self.held == self.all() {
                        SState::Terminating
                    } else {
                        SState::Round(self.missing(), 0)
                    };
                }
                _ if n + 1 >= POLL_TRIES => self.state = SState::Done(Outcome::NoAck),
                _ => self.state = SState::Polling(n + 1),
            },
            _ => {}
        }
    }
}

/// State of the link at the receiving station.
#[derive(Clone, Debug, PartialEq)]
pub enum RState {
    Idle,
    Linked,
    Finished, // TERM received
    Dropped,  // nothing heard for IDLE_SLOTS
}

/// The receiving station (spec 8.5, 8.6). Answers only CALL and POLL addressed to it.
pub struct Responder {
    me: u32,
    business: bool,
    pub accept: bool,
    state: RState,
    peer: u32,
    link: u8,
    nparts: usize,
    held: Vec<Option<Payload>>,
    sums: Vec<Vec<f64>>,
    copies: Vec<u32>,
    queue: Vec<usize>,
    pos: usize,
    idle: u32,
    last_snr: f64,
}

impl Responder {
    pub fn new(me: u32, business: bool) -> Responder {
        Responder {
            me,
            business,
            accept: true,
            state: RState::Idle,
            peer: 0,
            link: 0,
            nparts: 0,
            held: Vec::new(),
            sums: Vec::new(),
            copies: Vec::new(),
            queue: Vec::new(),
            pos: 0,
            idle: 0,
            last_snr: 0.0,
        }
    }

    pub fn state(&self) -> &RState {
        &self.state
    }

    /// Peer and link of the current or last link.
    pub fn link(&self) -> Option<(u32, u8)> {
        (self.state != RState::Idle).then_some((self.peer, self.link))
    }

    /// Bitmap of the parts held (bit k = part k).
    pub fn bitmap(&self) -> u8 {
        self.held
            .iter()
            .enumerate()
            .filter(|(_, h)| h.is_some())
            .fold(0, |b, (k, _)| b | (1 << k))
    }

    /// Copies of each part received with DATA sync (decoded or not).
    pub fn copies(&self) -> &[u32] {
        &self.copies
    }

    /// The parts held, in order (None for a part still missing).
    pub fn parts(&self) -> &[Option<Payload>] {
        &self.held
    }

    /// The whole message once every part is held (spec 5.7: parts join by concatenation).
    pub fn message(&self, m: &Model, markers: bool) -> Option<String> {
        if self.nparts == 0 || self.held.iter().any(|h| h.is_none()) {
            return None;
        }
        Some(
            self.held
                .iter()
                .map(|h| textcodec::decode_bits(&h.as_ref().unwrap().body, m, markers))
                .collect(),
        )
    }

    fn short(&self, t: FrameType, info: Info) -> ShortFrame {
        ShortFrame::new(t, self.business, self.link, self.me, self.peer, info)
    }

    fn snr6(v: f64) -> i8 {
        v.round().clamp(-32.0, 31.0) as i8
    }

    fn missing(&self) -> Vec<usize> {
        (0..self.nparts)
            .filter(|&k| self.held[k].is_none())
            .collect()
    }

    /// Accept a decoded DATA payload if it belongs to this link.
    fn take(&mut self, p: &[u8]) -> Option<usize> {
        let pl = parse_payload(p)?;
        let k = pl.header.part as usize;
        let ours = pl.header.ftype == 0
            && pl.header.link == self.link
            && ident::pack(&pl.sender) == Some(self.peer)
            && pl.dest.as_deref().and_then(ident::pack) == Some(self.me)
            && k < self.nparts;
        if !ours {
            return None;
        }
        if self.held[k].is_none() {
            self.held[k] = Some(pl);
        }
        Some(k)
    }

    /// One slot. `shorts` are the short frames decoded in sub-slot A; `data` is the DATA
    /// observation of the slot (`Receiver::observe`), and `decode` decodes summed soft values
    /// (`Receiver::decode_llr`). Returns the frame to send in sub-slot B, if any.
    pub fn slot(
        &mut self,
        shorts: &[ShortDecoded],
        data: Option<&Observation>,
        decode: &dyn Fn(&[f64]) -> Option<Vec<u8>>,
    ) -> Option<ShortFrame> {
        if matches!(self.state, RState::Finished | RState::Dropped) {
            self.state = RState::Idle;
        }
        let to_me = |f: &ShortFrame| f.to == self.me;
        // A CALL addressed to us (a new link, or a repeat because our RESP was lost).
        if let Some(c) = shorts
            .iter()
            .find(|s| s.frame.ftype == FrameType::Call && to_me(&s.frame))
        {
            let same = self.state == RState::Linked
                && c.frame.from == self.peer
                && c.frame.link == self.link;
            if self.state == RState::Idle || same {
                if let Info::Call { parts, .. } = c.frame.info() {
                    if !same {
                        self.peer = c.frame.from;
                        self.link = c.frame.link;
                        self.nparts = parts as usize;
                        self.held = vec![None; self.nparts];
                        self.sums = vec![vec![0.0; 1152]; self.nparts];
                        self.copies = vec![0; self.nparts];
                    }
                    if !self.accept {
                        return Some(self.short(
                            FrameType::Resp,
                            Info::Resp {
                                snr_db: Self::snr6(c.snr_db),
                                accept: false,
                            },
                        ));
                    }
                    self.state = RState::Linked;
                    self.queue = self.missing();
                    self.pos = 0;
                    self.idle = 0;
                    self.last_snr = c.snr_db;
                    return Some(self.short(
                        FrameType::Resp,
                        Info::Resp {
                            snr_db: Self::snr6(c.snr_db),
                            accept: true,
                        },
                    ));
                }
            }
        }
        if self.state != RState::Linked {
            return None;
        }
        let ours = |f: &ShortFrame| f.from == self.peer && f.to == self.me && f.link == self.link;
        if let Some(f) = shorts.iter().find(|s| ours(&s.frame)) {
            self.idle = 0;
            self.last_snr = f.snr_db;
            match f.frame.ftype {
                FrameType::Poll => {
                    // The next round carries the parts missing from this ACK.
                    self.queue = self.missing();
                    self.pos = 0;
                    return Some(self.short(
                        FrameType::Ack,
                        Info::Ack {
                            bitmap: self.bitmap(),
                            snr_db: Self::snr6(f.snr_db),
                        },
                    ));
                }
                FrameType::Term => {
                    self.state = RState::Finished;
                    return None;
                }
                _ => return None,
            }
        }
        // Otherwise this is a data slot of the current round.
        let expected = self.queue.get(self.pos).copied();
        self.pos += 1;
        match data {
            Some(o) => {
                self.idle = 0;
                if let Some(p) = &o.decoded {
                    if let Some(k) = self.take(p) {
                        self.copies[k] += 1;
                        // Realign the round if a slot was miscounted.
                        if let Some(i) = self.queue.iter().position(|&q| q == k) {
                            self.pos = i + 1;
                        }
                    }
                } else if let Some(k) = expected {
                    self.copies[k] += 1;
                    if self.held[k].is_none() {
                        for (s, l) in self.sums[k].iter_mut().zip(&o.llr) {
                            *s += l;
                        }
                        if let Some(p) = decode(&self.sums[k]) {
                            self.take(&p);
                        }
                    }
                }
            }
            None => {
                self.idle += 1;
                if self.idle >= IDLE_SLOTS {
                    self.state = RState::Dropped;
                }
            }
        }
        None
    }
}
