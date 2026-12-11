// SPDX-License-Identifier: GPL-3.0-or-later
//! Command line shared by `dispatch-sim` (simulator only) and `dispatch-station` (with radio).

use crate::air::{hms, Air};
use crate::sim::Ether;
use crate::station::{Event, Station};
use dispatch_core::ale::Outcome;
use dispatch_core::channel;
use dispatch_core::short::Priority;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

/// Parsed `--key value` options and `--flag`s.
#[derive(Clone, Debug, Default)]
pub struct Opts {
    pub cmd: String,
    vals: HashMap<String, String>,
    flags: Vec<String>,
    /// Arguments that are not options (sub-commands, file names), in order.
    pub pos: Vec<String>,
}

/// Options that take no value.
const FLAGS: &[&str] = &["answer", "business", "no-check", "help", "lsb"];

impl Opts {
    pub fn parse(args: &[String], extra_flags: &[&str]) -> Result<Opts, String> {
        let mut o = Opts::default();
        let mut it = args.iter();
        o.cmd = it.next().cloned().unwrap_or_default();
        while let Some(a) = it.next() {
            let Some(k) = a.strip_prefix("--") else {
                o.pos.push(a.clone());
                continue;
            };
            if FLAGS.contains(&k) || extra_flags.contains(&k) {
                o.flags.push(k.into());
            } else {
                let v = it.next().ok_or(format!("--{k} needs a value"))?;
                o.vals.insert(k.into(), v.clone());
            }
        }
        Ok(o)
    }
    pub fn get(&self, k: &str) -> Option<&str> {
        self.vals.get(k).map(|s| s.as_str())
    }
    pub fn need(&self, k: &str) -> Result<&str, String> {
        self.get(k).ok_or(format!("--{k} is required"))
    }
    pub fn flag(&self, k: &str) -> bool {
        self.flags.iter().any(|f| f == k)
    }
    pub fn num(&self, k: &str, default: f64) -> Result<f64, String> {
        self.get(k)
            .map(|v| v.parse().map_err(|_| format!("--{k}: not a number: {v}")))
            .unwrap_or(Ok(default))
    }
}

pub const USAGE_STATION: &str = "\
  listen --me ID [--answer] [--business]
        Monitor the channel and print every frame heard. With --answer, also act as the
        receiving station: answer CALL and POLL addressed to ID with RESP and ACK (short
        frames, under 500 Hz). Automatic replies are off unless --answer is given (spec 2.6).
  send --me ID --to ID --text TEXT [--priority routine|priority|emergency|test]
       [--business] [--no-check]
        Send an addressed message with the ALE procedure (spec 8.5). Listens for two clear
        slots first unless --no-check.
  bulletin --me ID --text TEXT [--repeat N] [--business] [--no-check]
        Send an unaddressed message without ALE: each DATA frame N times (default 2) in
        consecutive slots, for any station to decode. Listens for two clear slots first.";

pub const USAGE_SIM: &str = "\
  sim [--snr DB] [--channel awgn|good|moderate|poor|flat1|flat0.1] [--from ID] [--to ID]
      [--text TEXT] [--seed N] [--priority P]
        Two stations exchange a message over a simulated channel in virtual time (default
        -12 dB in 2500 Hz, AWGN). Both run the real receivers on simulated audio.";

pub fn priority(o: &Opts) -> Result<Priority, String> {
    Ok(match o.get("priority").unwrap_or("routine") {
        "routine" => Priority::Routine,
        "priority" => Priority::Priority,
        "emergency" => Priority::Emergency,
        "test" => Priority::Test,
        p => return Err(format!("unknown priority {p}")),
    })
}

/// One line for the operator.
pub fn format_event(e: &Event) -> String {
    match e {
        Event::Note(s) => s.clone(),
        Event::Sent(s) => format!("TX  {s}"),
        Event::HeardShort { desc, snr_db } => format!("RX  {desc}  ({snr_db:+.0} dB)"),
        Event::HeardData {
            from,
            to,
            part,
            more,
            text,
            snr_db,
        } => format!(
            "RX  DATA {from} > {} part {part}{}  ({snr_db:+.0} dB): {text}",
            to.as_deref().unwrap_or("all"),
            if *more { "+" } else { "" }
        ),
        Event::Message { from, text } => format!("MESSAGE from {from}:\n    {text}"),
        Event::Done { outcome, slots } => {
            let what = match outcome {
                Outcome::Delivered => "delivered",
                Outcome::NoAnswer => "no answer to CALL",
                Outcome::NoAck => "no ACK to POLL",
                Outcome::TimedOut => "gave up after 40 slots",
            };
            format!(
                "SEND {what} ({slots} slots, {:.1} min)",
                *slots as f64 / 2.0
            )
        }
    }
}

/// `listen` and `send` on a real (or any) radio.
pub fn run_station(o: &Opts, air: Box<dyn Air>, stop: &AtomicBool) -> Result<(), String> {
    let me = o.need("me")?.to_ascii_uppercase();
    let tag = me.clone();
    let log = move |t: f64, e: &Event| println!("{} {tag:<7} {}", hms(t), format_event(e));
    let mut st = Station::new(air, &me, o.flag("business"), &log)?;
    match o.cmd.as_str() {
        "listen" => {
            st.listen(o.flag("answer"), None, stop);
            Ok(())
        }
        "bulletin" => {
            let n = st.bulletin(
                o.need("text")?,
                o.num("repeat", 2.0)? as u32,
                !o.flag("no-check"),
            )?;
            println!("sent {n} frame(s)");
            Ok(())
        }
        "send" => {
            let out = st.send(
                o.need("to")?,
                o.need("text")?,
                priority(o)?,
                !o.flag("no-check"),
            )?;
            if out == Outcome::Delivered {
                Ok(())
            } else {
                Err("message not delivered".into())
            }
        }
        c => Err(format!("unknown command {c}")),
    }
}

pub const SAMPLE_TEXT: &str = "SHELTER AT LINCOLN ELEMENTARY IS OPEN WITH 40 COTS, WATER FOR 3 \
DAYS AND A GENERATOR. NEED BLANKETS, INFANT FORMULA AND TWO VOLUNTEERS FOR THE NIGHT SHIFT.";

/// Result of a simulated exchange.
pub struct SimResult {
    pub outcome: Option<Outcome>,
    pub received: Option<String>,
    pub lines: Vec<String>,
}

/// Two stations exchange `text` through the simulated channel; returns the transcript.
pub fn simulate(
    from: &str,
    to: &str,
    text: &str,
    chan: &str,
    snr_db: f64,
    seed: u64,
    prio: Priority,
) -> Result<SimResult, String> {
    let paths = channel::preset(chan).ok_or(format!("unknown channel {chan}"))?;
    let ether = Ether::new(2, &paths, snr_db, 45.0 * 30.0, seed);
    let lines = Mutex::new(Vec::<(f64, usize, String)>::new());
    let stop = AtomicBool::new(false);
    let received = Mutex::new(None::<String>);
    let mk_log = |who: &str, k: usize| {
        let who = who.to_ascii_uppercase();
        let lines = &lines;
        let received = &received;
        move |t: f64, e: &Event| {
            let mins = (t / 60.0) as u32;
            let l = format!(
                "+{:02}:{:04.1} {who:<7} {}",
                mins,
                t - 60.0 * mins as f64,
                format_event(e)
            );
            if let Event::Message { text, .. } = e {
                *received.lock().unwrap() = Some(text.clone());
            }
            lines.lock().unwrap().push((t, k, l));
        }
    };
    let (log_a, log_b) = (mk_log(from, 0), mk_log(to, 1));
    let outcome = std::thread::scope(|sc| -> Result<Option<Outcome>, String> {
        let rx = sc.spawn(|| -> Result<(), String> {
            let mut st = Station::new(Box::new(ether.air(1)), to, false, &log_b)?;
            st.listen(true, Some(45), &stop);
            Ok(())
        });
        let res = (|| {
            let mut st = Station::new(Box::new(ether.air(0)), from, false, &log_a)?;
            st.send(to, text, prio, false)
        })();
        // let the receiver finish the slot it is in, then stop it
        stop.store(true, Ordering::Relaxed);
        rx.join()
            .map_err(|_| "receiver thread panicked".to_string())??;
        res.map(Some)
    })?;
    let mut l = lines.into_inner().unwrap();
    l.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap().then(a.1.cmp(&b.1)));
    Ok(SimResult {
        outcome,
        received: received.into_inner().unwrap(),
        lines: l.into_iter().map(|x| x.2).collect(),
    })
}

/// `sim` command.
pub fn run_sim(o: &Opts) -> Result<(), String> {
    let from = o.get("from").unwrap_or("KQ4TGD");
    let to = o.get("to").unwrap_or("W1AW");
    let text = o.get("text").unwrap_or(SAMPLE_TEXT);
    let chan = o.get("channel").unwrap_or("awgn");
    let snr = o.num("snr", -12.0)?;
    let seed = o.num("seed", 1.0)? as u64;
    println!(
        "simulation: {from} -> {to}, {chan}, {snr:+.1} dB in 2500 Hz, seed {seed} (virtual time)"
    );
    let r = simulate(from, to, text, chan, snr, seed, priority(o)?)?;
    for l in &r.lines {
        println!("{l}");
    }
    match (&r.outcome, &r.received) {
        (Some(Outcome::Delivered), Some(t)) if t == text => {
            println!("OK: delivered and received intact");
            Ok(())
        }
        _ => Err("message not delivered intact".into()),
    }
}
