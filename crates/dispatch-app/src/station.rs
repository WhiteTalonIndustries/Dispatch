// SPDX-License-Identifier: GPL-3.0-or-later
//! A Dispatch station: runs the ALE procedure of spec 8.5 on an `Air`, slot by slot.

use crate::air::{next_slot, Air, A_WINDOW_END_S, B_WINDOW_END_S, SLOT_S, SUB_A_S, SUB_B_S};
use dispatch_core::ale::{data_parts, Outcome, RState, Responder, Sender, SubSlot, Tx};
use dispatch_core::frame::{body_bits, build_payload, encode_frame, parse_payload, Header};
use dispatch_core::ident;
use dispatch_core::ldpc::Ldpc;
use dispatch_core::rx::Receiver;
use dispatch_core::short::{short_audio, FrameType, Info, Priority, ShortFrame, ShortReceiver};
use dispatch_core::textcodec::{decode_bits, encode_text, split_message, Model};
use dispatch_core::tx;
use std::sync::atomic::{AtomicBool, Ordering};

/// Something worth telling the operator.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Note(String),
    /// A frame we transmitted.
    Sent(String),
    /// A short frame heard (any station).
    HeardShort {
        desc: String,
        snr_db: f64,
    },
    /// A DATA frame decoded (any station), with its text.
    HeardData {
        from: String,
        to: Option<String>,
        part: u8,
        more: bool,
        text: String,
        snr_db: f64,
    },
    /// A complete addressed message received over a link.
    Message {
        from: String,
        text: String,
    },
    /// The outcome of a message we sent.
    Done {
        outcome: Outcome,
        slots: u32,
    },
}

pub type Log<'a> = &'a (dyn Fn(f64, &Event) + Sync);

pub struct Station<'a> {
    pub air: Box<dyn Air + 'a>,
    pub me: String,
    pub business: bool,
    me_id: u32,
    model: Model,
    drx: Receiver,
    srx: ShortReceiver,
    data_code: Ldpc,
    short_code: Ldpc,
    log: Log<'a>,
}

fn name(id: u32) -> String {
    ident::unpack(id).unwrap_or_else(|| format!("#{id}"))
}

/// One line describing a short frame.
pub fn describe(f: &ShortFrame) -> String {
    let kind = match f.ftype {
        FrameType::Call => "CALL",
        FrameType::Resp => "RESP",
        FrameType::Ack => "ACK",
        FrameType::Poll => "POLL",
        FrameType::Term => "TERM",
        FrameType::Sound => "SOUND",
        FrameType::Data => "DATA",
    };
    let info = match f.info() {
        Info::Call { parts, priority } => format!(" {parts} part(s), {priority:?}"),
        Info::Resp { snr_db, accept } => {
            format!(
                " {} SNR {snr_db:+} dB",
                if accept { "accept" } else { "refuse" }
            )
        }
        Info::Ack { bitmap, snr_db } => format!(" parts {bitmap:08b} SNR {snr_db:+} dB"),
        Info::None => String::new(),
    };
    format!(
        "{kind} {} > {} link {}{info}",
        name(f.from),
        name(f.to),
        f.link
    )
}

impl<'a> Station<'a> {
    pub fn new(
        air: Box<dyn Air + 'a>,
        me: &str,
        business: bool,
        log: Log<'a>,
    ) -> Result<Station<'a>, String> {
        let me = me.to_ascii_uppercase();
        let me_id = ident::pack(&me).ok_or(format!("invalid identifier {me} (spec 5.3)"))?;
        Ok(Station {
            air,
            me,
            business,
            me_id,
            model: Model::v1(),
            drx: Receiver::new(),
            srx: ShortReceiver::new(),
            data_code: Ldpc::data(),
            short_code: Ldpc::short(),
            log,
        })
    }

    fn emit(&self, e: Event) {
        (self.log)(self.air.now(), &e);
    }

    fn emit_at(&self, t: f64, e: Event) {
        (self.log)(t, &e);
    }

    fn send_short(&mut self, ts: f64, sub: SubSlot, f: &ShortFrame) {
        let t0 = ts + if sub == SubSlot::A { SUB_A_S } else { SUB_B_S };
        let a = short_audio(&self.short_code, f);
        self.emit_at(t0.max(self.air.now()), Event::Sent(describe(f)));
        self.air.transmit(t0, &a);
    }

    fn send_data(&mut self, ts: f64, p: &[u8]) {
        let a = tx::modulate(&encode_frame(&self.data_code, p));
        let t0 = (ts + SUB_A_S).max(self.air.now());
        if let Some(pl) = parse_payload(p) {
            self.emit_at(
                t0,
                Event::Sent(format!(
                    "DATA {} > {} link {} part {}{}",
                    pl.sender,
                    pl.dest.as_deref().unwrap_or("all"),
                    pl.header.link,
                    pl.header.part,
                    if pl.header.more == 1 { " (more)" } else { "" }
                )),
            );
        }
        self.air.transmit(t0, &a);
    }

    /// Short frames in one sub-slot window, logged.
    fn hear_short(&mut self, t0: f64, t1: f64) -> Vec<dispatch_core::short::ShortDecoded> {
        let y = self.air.capture(t0, t1);
        let got = self.srx.receive(&y);
        for d in &got {
            self.emit(Event::HeardShort {
                desc: describe(&d.frame),
                snr_db: d.snr_db,
            });
        }
        got
    }

    fn log_data(&self, p: &[u8], snr_db: f64) {
        if let Some(pl) = parse_payload(p) {
            self.emit(Event::HeardData {
                from: pl.sender,
                to: pl.dest,
                part: pl.header.part,
                more: pl.header.more == 1,
                text: decode_bits(&pl.body, &self.model, false),
                snr_db,
            });
        }
    }

    /// Listen (and, with `answer`, act as the receiving station of spec 8.5) until `stop` is set
    /// or `max_slots` slots have passed. Every frame heard is logged.
    pub fn listen(&mut self, answer: bool, max_slots: Option<u32>, stop: &AtomicBool) {
        let mut r = Responder::new(self.me_id, self.business);
        let mut ts = next_slot(self.air.now());
        let mut reported = false;
        let mut n = 0;
        while !stop.load(Ordering::Relaxed) && max_slots.map(|m| n < m).unwrap_or(true) {
            n += 1;
            let shorts = self.hear_short(ts, ts + A_WINDOW_END_S);
            let for_me = shorts.iter().any(|s| s.frame.to == self.me_id);
            let dec = |l: &[f64]| self.drx.decode_llr(l);
            if answer && for_me {
                let before = r.link();
                if let Some(reply) = r.slot(&shorts, None, &dec) {
                    if r.link() != before {
                        reported = false;
                    }
                    self.send_short(ts, SubSlot::B, &reply);
                }
            } else {
                let y = self.air.capture(ts, ts + SLOT_S);
                let obs = self.drx.observe(&y);
                if let Some(o) = &obs {
                    if let Some(p) = &o.decoded {
                        self.log_data(p, o.snr_db);
                    }
                }
                if answer {
                    let had = r.parts().iter().filter(|p| p.is_some()).count();
                    r.slot(&shorts, obs.as_ref(), &dec);
                    let now = r.parts().iter().filter(|p| p.is_some()).count();
                    if now > had && obs.as_ref().map(|o| o.decoded.is_none()).unwrap_or(false) {
                        let c = r.copies().to_vec();
                        self.emit(Event::Note(format!(
                            "part decoded by combining copies {c:?}"
                        )));
                    }
                }
            }
            if answer && !reported {
                if let (Some(text), Some((peer, _))) = (r.message(&self.model, false), r.link()) {
                    self.emit(Event::Message {
                        from: name(peer),
                        text,
                    });
                    reported = true;
                }
            }
            if answer && *r.state() == RState::Dropped {
                self.emit(Event::Note(
                    "link dropped: nothing heard for 12 slots".into(),
                ));
            }
            ts += SLOT_S;
        }
    }

    /// Listen for two slots in a row with no frame of this mode heard (spec 8.5 step 1), up to
    /// `max_wait` slots. Returns the slot start at which to call, or None if the channel stayed busy.
    pub fn channel_check(&mut self, max_wait: u32) -> Option<f64> {
        let mut ts = next_slot(self.air.now());
        let mut clear = 0;
        for _ in 0..max_wait {
            let shorts = self.hear_short(ts, ts + A_WINDOW_END_S);
            let y = self.air.capture(ts, ts + SLOT_S);
            let data = self.drx.receive(&y);
            for d in &data {
                self.log_data(&d.payload, d.snr_db);
            }
            ts += SLOT_S;
            if shorts.is_empty() && data.is_empty() {
                clear += 1;
                if clear == 2 {
                    return Some(ts);
                }
            } else {
                clear = 0;
                self.emit(Event::Note("channel busy".into()));
            }
        }
        None
    }

    /// Send an unaddressed bulletin (spec 8.5, item 8): no ALE; each part is sent `repeat` times
    /// in consecutive slots so receivers can combine the copies. With `check`, listen first.
    /// Returns the number of frames sent.
    pub fn bulletin(&mut self, text: &str, repeat: u32, check: bool) -> Result<usize, String> {
        let parts = split_message(text, &self.model, body_bits(false), 8)?;
        let n = parts.len();
        let payloads = parts
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let body = encode_text(t, &self.model).map_err(|e| format!("{e:?}"))?;
                let h = Header {
                    ftype: 0,
                    version: 0,
                    profile: self.business as u8,
                    more: (i + 1 < n) as u8,
                    part: i as u8,
                    link: 0,
                };
                build_payload(&h, &self.me, None, &body).map_err(|e| format!("{e:?}"))
            })
            .collect::<Result<Vec<_>, String>>()?;
        self.emit(Event::Note(format!(
            "bulletin: {n} part(s), each sent {repeat} time(s)"
        )));
        let mut ts = if check {
            self.emit(Event::Note("listening for two clear slots".into()));
            self.channel_check(20)
                .ok_or("channel busy for 10 minutes; not sending")?
        } else {
            next_slot(self.air.now())
        };
        let mut sent = 0;
        for p in &payloads {
            for _ in 0..repeat.max(1) {
                self.send_data(ts, p);
                self.air.idle_until(ts + SLOT_S);
                ts += SLOT_S;
                sent += 1;
            }
        }
        Ok(sent)
    }

    /// Send a SOUND beacon in sub-slot A of the next slot (spec 8.7): link 0, addressed to
    /// ourselves.
    pub fn sound(&mut self) {
        let ts = next_slot(self.air.now());
        let f = ShortFrame::new(
            FrameType::Sound,
            self.business,
            0,
            self.me_id,
            self.me_id,
            Info::None,
        );
        self.send_short(ts, SubSlot::A, &f);
        self.air.idle_until(ts + SLOT_S);
    }

    /// Send a message to `to` (spec 8.5). With `check`, listen first (spec 8.5 step 1).
    pub fn send(
        &mut self,
        to: &str,
        text: &str,
        priority: Priority,
        check: bool,
    ) -> Result<Outcome, String> {
        let to = to.to_ascii_uppercase();
        let peer = ident::pack(&to).ok_or(format!("invalid identifier {to} (spec 5.3)"))?;
        let h = (self.air.now().to_bits() ^ ((self.me_id as u64) << 32) ^ peer as u64)
            .wrapping_mul(0x9E3779B97F4A7C15);
        let link = 1 + ((h >> 32) % 63) as u8;
        let parts = data_parts(text, &self.model, &self.me, &to, link, self.business)?;
        self.emit(Event::Note(format!(
            "message to {to}: {} part(s), link {link}",
            parts.len()
        )));
        let mut ts = if check {
            self.emit(Event::Note("listening for two clear slots".into()));
            self.channel_check(20)
                .ok_or("channel busy for 10 minutes; not calling")?
        } else {
            next_slot(self.air.now())
        };
        let mut s = Sender::new(self.me_id, peer, link, self.business, priority, parts);
        loop {
            let plan = s.plan();
            match &plan.tx {
                Tx::Short(sub, f) => self.send_short(ts, *sub, f),
                Tx::Data(p) => self.send_data(ts, p),
                Tx::Nothing => {}
            }
            if plan.listen_b {
                let heard: Vec<ShortFrame> = self
                    .hear_short(ts + SLOT_S / 2.0, ts + B_WINDOW_END_S)
                    .into_iter()
                    .map(|d| d.frame)
                    .collect();
                s.heard(&heard);
            } else {
                self.air.idle_until(ts + SLOT_S);
            }
            ts += SLOT_S;
            if let Some(o) = s.outcome() {
                self.emit(Event::Done {
                    outcome: o,
                    slots: s.slots_used(),
                });
                return Ok(o);
            }
        }
    }
}
