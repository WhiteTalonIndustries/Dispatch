// SPDX-License-Identifier: GPL-3.0-or-later
//! The operator engine behind the GUI: FT8 and JS8 (normal speed) on 15 s UTC slots, FT4 on
//! 7.5 s slots, RTTY and CW streaming, Dispatch, and SWL (receive only). Any mode can record the
//! received audio to a WAV file.
//!
//! One thread owns the radio (`Air`): it captures audio in short chunks, turns each chunk into a
//! waterfall row, collects each slot's audio and hands it to a decoder thread, and transmits
//! queued messages at slot starts (FT8 in the chosen even/odd period, JS8 in consecutive slots,
//! one frame per slot). The GUI only reads and writes `Shared`; the radio is half duplex, so
//! nothing is captured or decoded while transmitting.

use crate::air::Air;
use crate::auto::{Ft8Auto, Ft8Step, Js8Auto, Js8Station};
use crate::inbox::Inbox;
use crate::js8msg::{Assembler, Js8Msg};
use crate::rec::Recorder;
use crate::station;
use dispatch_core::ale::Outcome;
use dispatch_core::fft::{Fft, C};
use dispatch_core::short::Priority;
use dispatch_core::FS;
use dispatch_modes::{cw, ft4, ft8, js8, rtty};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

/// Slot length for FT8 and JS8 normal.
pub const SLOT_S: f64 = 15.0;
/// Slot length for FT4.
pub const FT4_SLOT_S: f64 = ft4::SLOT_S;
/// Waterfall row period, s (1500 samples).
pub const ROW_S: f64 = 0.125;
/// Waterfall FFT length (5.86 Hz bins).
pub const NFFT: usize = 2048;
/// Waterfall rows cover 0 to `WF_HZ`.
pub const WF_HZ: f64 = 3000.0;
/// Waterfall bins per row.
pub const WF_BINS: usize = (WF_HZ * NFFT as f64 / FS as f64) as usize; // 512
/// Signals start 0.5 s into their slot.
pub const TX_DELAY_S: f64 = 0.5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Ft8,
    Ft4,
    Js8,
    Rtty,
    Cw,
    Dispatch,
    /// Shortwave listening: receive (and record) only, never transmit.
    Swl,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Mode::Ft8 => "FT8",
            Mode::Ft4 => "FT4",
            Mode::Js8 => "JS8",
            Mode::Rtty => "RTTY",
            Mode::Cw => "CW",
            Mode::Dispatch => "DISPATCH",
            Mode::Swl => "SWL",
        }
    }

    /// The slot length of a slotted mode (FT8, FT4, JS8), s; 15 for the others.
    pub fn slot_s(self) -> f64 {
        match self {
            Mode::Ft4 => FT4_SLOT_S,
            _ => SLOT_S,
        }
    }

    /// FT8 and FT4: messages of the same form, sent in even or odd periods.
    pub fn is_ftx(self) -> bool {
        matches!(self, Mode::Ft8 | Mode::Ft4)
    }

    /// Decoded in slots (FT8, FT4, JS8).
    pub fn slotted(self) -> bool {
        matches!(self, Mode::Ft8 | Mode::Ft4 | Mode::Js8)
    }

    /// Never transmits.
    pub fn rx_only(self) -> bool {
        self == Mode::Swl
    }
}

#[derive(Clone, Debug)]
pub struct Settings {
    pub mode: Mode,
    pub mycall: String,
    pub grid: String,
    /// Audio frequency of tone 0 when transmitting, Hz.
    pub tx_hz: f64,
    /// FT8: transmit in even periods (:00, :30) if true, odd (:15, :45) if false.
    pub tx_even: bool,
    /// Dispatch: answer calls addressed to us (spec 8.5 receiving station).
    pub answer: bool,
    /// Dispatch: listen for two clear slots before calling or sending a bulletin.
    pub check: bool,
    /// Answer queries automatically (JS8 SNR?, GRID?, INFO?, HEARING?, QUERY MSGS, MSG ...).
    pub auto_reply: bool,
    /// FT8: send the next message of a QSO automatically (control operator present).
    pub auto_seq: bool,
    /// JS8: acknowledge heartbeats (JS8Call's HB network).
    pub hb_net: bool,
    /// Beacon (JS8 heartbeat, FT8/RTTY CQ, Dispatch SOUND) every this many minutes; 0 = off.
    /// Starting transmissions needs a control operator present (SPEC.md 2.6).
    pub beacon_min: u32,
    /// Dispatch: deliver messages left with us ("TO:CALL text") when we hear CALL. Starts a
    /// CALL, so it needs a control operator present (SPEC.md 8.6, 8.13).
    pub forward: bool,
    /// JS8 INFO and STATUS replies.
    pub info: String,
    pub status: String,
    /// Groups we belong to ("@TTP").
    pub groups: Vec<String>,
    /// Where the message store is kept (read when the engine starts).
    pub inbox: Option<std::path::PathBuf>,
    /// RTTY: mark and space swapped (a station sending inverted).
    pub rtty_rev: bool,
    /// CW: sending speed, words per minute.
    pub cw_wpm: f64,
    /// Where the received audio is being recorded, if it is.
    pub rec: Option<Arc<Recorder>>,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            mode: Mode::Ft8,
            mycall: String::new(),
            grid: String::new(),
            tx_hz: 1500.0,
            tx_even: true,
            answer: false,
            check: true,
            auto_reply: false,
            auto_seq: false,
            hb_net: false,
            beacon_min: 0,
            forward: false,
            info: String::new(),
            status: String::new(),
            groups: Vec::new(),
            inbox: None,
            rtty_rev: false,
            cw_wpm: 20.0,
            rec: None,
        }
    }
}

/// A message to send.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TxRequest {
    pub text: String,
    /// FT8: send again every matching period until halted (like WSJT-X "Enable Tx").
    pub repeat: bool,
    /// Sent under automatic control (an automatic reply, auto-sequencing or a beacon).
    pub auto: bool,
    /// Audio frequency to use instead of the TX offset (JS8 heartbeats go in 500-1000 Hz).
    pub hz: Option<f64>,
}

/// What the engine reports.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Decode(Heard),
    /// Transmission of `text` started at UTC `t` (slot start), at `hz`.
    Tx {
        t: f64,
        mode: Mode,
        hz: f64,
        text: String,
        /// Sent under automatic control.
        auto: bool,
    },
    /// A complete JS8 message (its frames were also reported one by one).
    Js8(Js8Msg),
    /// FT8 auto-sequencing chose the next message (and period); the GUI shows it.
    AutoTx {
        text: String,
        even: bool,
    },
    /// A transmission finished (or was halted).
    TxDone,
    Note(String),
    Error(String),
    /// RTTY text as it arrives.
    Text(String),
    /// Something the Dispatch station did or heard, at UTC `t`.
    Station {
        t: f64,
        ev: station::Event,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Heard {
    /// UTC start of the slot it was heard in.
    pub t: f64,
    pub mode: Mode,
    pub snr_db: f64,
    pub dt_s: f64,
    pub freq_hz: f64,
    pub text: String,
    /// JS8 transmission type bits (first 1, last 2, data 4); 0 for FT8.
    pub itype: u8,
}

/// State shared between the engine and the GUI.
#[derive(Default)]
pub struct Shared {
    pub settings: Settings,
    pub tx: Option<TxRequest>,
    /// Set by the GUI to stop transmitting and clear `tx`: at once in RTTY and CW, between frames
    /// in the other modes.
    pub halt: bool,
    /// New waterfall rows (dB per bin, `WF_BINS` each), oldest first; the GUI drains them.
    pub rows: VecDeque<Vec<f32>>,
    /// New events; the GUI drains them.
    pub events: Vec<Event>,
    pub transmitting: bool,
    /// Receive level of the last row, dBFS (RMS), for a level meter.
    pub level_dbfs: f64,
    pub running: bool,
    /// Automatic transmissions waiting (replies, beacons); sent when `tx` is free.
    pub queue: VecDeque<TxRequest>,
    /// The message store.
    pub inbox: Inbox,
    /// When and what we last transmitted (for beacons and AGN?).
    pub last_tx_t: f64,
    pub last_tx_text: String,
    /// When something addressed to us was last heard (beacons hold off during a QSO).
    pub last_for_me_t: f64,
    /// CW: the speed being received, words per minute (0 before any).
    pub cw_rx_wpm: f64,
}

/// The running engine; dropping it stops the threads.
pub struct Engine {
    shared: Arc<Mutex<Shared>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Engine {
    /// Start on a radio made by `open` (called on the engine thread, because sound streams may
    /// not be movable between threads).
    pub fn start<F>(open: F, settings: Settings) -> Engine
    where
        F: FnOnce() -> Result<Box<dyn Air>, String> + Send + 'static,
    {
        let inbox = Inbox::open(settings.inbox.as_deref());
        let shared = Arc::new(Mutex::new(Shared {
            settings,
            running: true,
            inbox,
            ..Shared::default()
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let (sh, st) = (shared.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            match open() {
                Ok(air) => run(air, &sh, &st),
                Err(e) => sh.lock().unwrap().events.push(Event::Error(e)),
            }
            let mut s = sh.lock().unwrap();
            s.running = false;
            s.transmitting = false;
        });
        Engine {
            shared,
            stop,
            thread: Some(thread),
        }
    }

    pub fn shared(&self) -> Arc<Mutex<Shared>> {
        self.shared.clone()
    }

    /// Stop and wait for the threads (at most one chunk, or the rest of a frame being sent).
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Is the slot starting at `t` an even period (:00 or :30)?
pub fn is_even(t: f64) -> bool {
    is_even_in(t, SLOT_S)
}

/// Is the slot of `slot_s` seconds starting at `t` an even period?
pub fn is_even_in(t: f64, slot_s: f64) -> bool {
    ((t / slot_s).round() as i64).rem_euclid(2) == 0
}

/// Audio of each frame of a message (one per slot), 12 kHz, unit amplitude.
pub fn frames(s: &Settings, text: &str, hash: &mut ft8::CallHash) -> Result<Vec<Vec<f64>>, String> {
    match s.mode {
        Mode::Ft8 => Ok(vec![ft8::encode(text, s.tx_hz, hash)?]),
        Mode::Ft4 => Ok(vec![ft4::encode(text, s.tx_hz, hash)?]),
        Mode::Js8 => {
            if s.mycall.trim().is_empty() {
                return Err("set your callsign first".into());
            }
            js8::message::build(&s.mycall, &grid4(&s.grid), text)?
                .iter()
                .map(|(f, t)| Ok(js8::modulate(&js8::tones(f, *t)?, s.tx_hz)))
                .collect()
        }
        Mode::Rtty | Mode::Cw | Mode::Dispatch | Mode::Swl => Err("not a slotted mode".into()),
    }
}

struct Spectrum {
    fft: Fft,
    window: Vec<f64>,
    hist: VecDeque<f64>,
}

impl Spectrum {
    fn new() -> Spectrum {
        let window = (0..NFFT)
            .map(|i| 0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / NFFT as f64).cos())
            .collect();
        Spectrum {
            fft: Fft::new(NFFT),
            window,
            hist: VecDeque::from(vec![0.0; NFFT]),
        }
    }

    /// Add a chunk; returns the row (dB per bin, 0 dB = full-scale sine) and the chunk's RMS.
    fn push(&mut self, x: &[f64]) -> (Vec<f32>, f64) {
        for &v in x {
            self.hist.pop_front();
            self.hist.push_back(v);
        }
        let z: Vec<C> = self
            .hist
            .iter()
            .zip(&self.window)
            .map(|(&v, &w)| C::new(v * w, 0.0))
            .collect();
        let y = self.fft.forward(&z);
        // a full-scale sine gives |Y| = NFFT/4 with a Hann window
        let norm = (NFFT as f64 / 4.0).powi(2);
        let row = y[..WF_BINS]
            .iter()
            .map(|c| (10.0 * (c.norm_sqr() / norm).max(1e-14).log10()) as f32)
            .collect();
        let p = x.iter().map(|v| v * v).sum::<f64>() / x.len().max(1) as f64;
        (row, 10.0 * p.max(1e-20).log10())
    }
}

/// A slot's audio for the decoder.
struct SlotAudio {
    t: f64,
    mode: Mode,
    x: Vec<f64>,
}

fn decoder(rx: mpsc::Receiver<SlotAudio>, sh: Arc<Mutex<Shared>>) {
    let mut hash = ft8::CallHash::new();
    let mut asm = Assembler::new();
    let mut js8auto = Js8Auto::new();
    let mut ft8auto = Ft8Auto::default();
    for s in rx {
        let heard: Vec<Heard> = match s.mode {
            Mode::Ft8 => ft8::decode(&s.x, &mut hash)
                .into_iter()
                .map(|d| Heard {
                    t: s.t,
                    mode: s.mode,
                    snr_db: d.snr_db,
                    dt_s: d.dt_s,
                    freq_hz: d.freq_hz,
                    text: d.text,
                    itype: 0,
                })
                .collect(),
            Mode::Ft4 => ft4::decode(&s.x, &mut hash)
                .into_iter()
                .map(|d| Heard {
                    t: s.t,
                    mode: s.mode,
                    snr_db: d.snr_db,
                    dt_s: d.dt_s,
                    freq_hz: d.freq_hz,
                    text: d.text,
                    itype: 0,
                })
                .collect(),
            Mode::Js8 => js8::decode(&s.x)
                .into_iter()
                .map(|d| Heard {
                    t: s.t,
                    mode: s.mode,
                    snr_db: d.snr_db,
                    dt_s: d.dt_s,
                    freq_hz: d.freq_hz,
                    text: d.text,
                    itype: d.itype,
                })
                .collect(),
            _ => Vec::new(),
        };
        let mut g = sh.lock().unwrap();
        let me = g.settings.mycall.trim().to_ascii_uppercase();
        let now = s.t + s.mode.slot_s();
        if !me.is_empty()
            && heard.iter().any(|h| {
                h.text
                    .split(|c: char| c.is_whitespace() || c == ':')
                    .any(|w| w == me)
                    && !h.text.starts_with(&format!("{me}:"))
            })
        {
            g.last_for_me_t = now;
        }
        g.events.extend(heard.iter().cloned().map(Event::Decode));
        match s.mode {
            Mode::Js8 => {
                for h in &heard {
                    if let Some((from, _)) = h.text.split_once(':') {
                        if is_call(from.trim()) {
                            js8auto.note_heard(from.trim(), s.t);
                        }
                    }
                    let Some(m) = asm.push(h) else { continue };
                    g.events.push(Event::Js8(m.clone()));
                    let set = g.settings.clone();
                    let last_tx = g.last_tx_text.clone();
                    let st = Js8Station {
                        me: &me,
                        grid: &set.grid,
                        info: &set.info,
                        status: &set.status,
                        groups: &set.groups,
                        hb_net: set.hb_net,
                        last_tx: &last_tx,
                    };
                    let reply = if set.auto_reply {
                        js8auto.reply(&m, &st, &mut g.inbox, now)
                    } else {
                        // messages left for us are kept even when replies are off
                        js8auto.store(&m, &st, &mut g.inbox);
                        None
                    };
                    if let Some(text) = reply {
                        // heartbeat acknowledgements go where heartbeats live
                        let hz = m.heartbeat.then_some(m.freq_hz.clamp(500.0, 1000.0));
                        g.queue.push_back(TxRequest {
                            text,
                            repeat: false,
                            auto: true,
                            hz,
                        });
                    }
                }
            }
            Mode::Ft8 | Mode::Ft4 if g.settings.auto_seq => {
                let calling_cq = g.tx.as_ref().is_some_and(|t| t.text.starts_with("CQ "));
                let set = g.settings.clone();
                match ft8auto.step(&heard, &me, &set.grid, calling_cq) {
                    Ft8Step::Send(req, even) => {
                        g.settings.tx_even = even;
                        g.events.push(Event::AutoTx {
                            text: req.text.clone(),
                            even,
                        });
                        g.tx = Some(req);
                    }
                    Ft8Step::Done(dx) => {
                        if g.tx.as_ref().is_some_and(|t| t.text.contains(&dx)) {
                            g.tx = None;
                        }
                        g.events
                            .push(Event::Note(format!("QSO with {dx} complete")));
                    }
                    Ft8Step::Nothing => {}
                }
            }
            _ => {}
        }
    }
}

/// The waterfall and level meter for a radio used outside the engine.
pub struct Meter(Spectrum);

impl Default for Meter {
    fn default() -> Meter {
        Meter(Spectrum::new())
    }
}

impl Meter {
    /// A row and the level (dBFS) from the next `ROW_S` of audio.
    pub fn row(&mut self, x: &[f64]) -> (Vec<f32>, f64) {
        self.0.push(&x[..x.len().min(ROW_N)])
    }
}

const ROW_N: usize = (ROW_S * FS as f64) as usize;
/// Keep at most this many undrained rows (a minute), in case the GUI stalls.
const MAX_ROWS: usize = 480;

/// The radio as every mode sees it: captures in waterfall-row pieces (so the waterfall runs in
/// real time whatever window a mode asks for), reports transmissions, and gives up quickly once
/// the operator switches mode or stops.
struct Tap<'a> {
    air: Box<dyn Air>,
    sh: &'a Arc<Mutex<Shared>>,
    stop: &'a AtomicBool,
    /// Set when the current mode should hand back control (a transmit request, a mode change,
    /// or stop); Dispatch listening ends its slot on it.
    brk: Arc<AtomicBool>,
    mode: Mode,
    spec: Spectrum,
    /// End of the newest waterfall row, so re-read audio is not drawn twice.
    row_t: f64,
    /// The last 30 s of waterfall rows, to find a quiet frequency.
    recent: VecDeque<Vec<f32>>,
}

impl Tap<'_> {
    /// The quietest `width_hz` band between `lo` and `hi` over the last 30 s.
    fn quiet_hz(&self, lo: f64, hi: f64, width_hz: f64) -> f64 {
        let bin = WF_HZ / WF_BINS as f64;
        let mut best = (f64::INFINITY, lo);
        let mut f = lo;
        while f + width_hz <= hi {
            let (b0, b1) = ((f / bin) as usize, ((f + width_hz) / bin) as usize);
            let e: f64 = self
                .recent
                .iter()
                .map(|r| {
                    r[b0..b1.min(r.len())]
                        .iter()
                        .map(|&v| 10f64.powf(v as f64 / 10.0))
                        .sum::<f64>()
                })
                .sum();
            if e < best.0 {
                best = (e, f);
            }
            f += 10.0;
        }
        best.1
    }

    fn beacon_due(&self, min_minutes: u32) -> bool {
        beacon_due(self.sh, self.now(), min_minutes)
    }

    /// Should the current mode stop at once (mode changed, or the engine is stopping)?
    fn leaving(&self) -> bool {
        self.stop.load(Ordering::Relaxed) || self.sh.lock().unwrap().settings.mode != self.mode
    }
}

impl Air for Tap<'_> {
    fn now(&self) -> f64 {
        self.air.now()
    }

    fn capture(&mut self, t0: f64, t1: f64) -> Vec<f64> {
        let mut out = Vec::with_capacity(((t1 - t0).max(0.0) * FS as f64) as usize + 1);
        let mut t = t0;
        while t < t1 - 1e-9 {
            let te = (t + ROW_S).min(t1);
            let n = ((te - t) * FS as f64).round() as usize;
            if self.leaving() {
                self.brk.store(true, Ordering::Relaxed);
                out.resize(out.len() + n, 0.0);
                t = te;
                continue;
            }
            let x = self.air.capture(t, te);
            if te > self.row_t + 1e-6 {
                self.row_t = te;
                let (row, level) = self.spec.push(&x[..x.len().min(ROW_N)]);
                self.recent.push_back(row.clone());
                if self.recent.len() > 240 {
                    self.recent.pop_front();
                }
                let mut g = self.sh.lock().unwrap();
                if let Some(r) = &g.settings.rec {
                    r.write(&x);
                }
                g.rows.push_back(row);
                while g.rows.len() > MAX_ROWS {
                    g.rows.pop_front();
                }
                g.level_dbfs = level;
                let beacon = self.mode == Mode::Dispatch
                    && g.settings.beacon_min > 0
                    && g.tx.is_none()
                    && g.queue.is_empty()
                    && te - g.last_tx_t >= g.settings.beacon_min.max(60) as f64 * 60.0
                    && te - g.last_for_me_t >= 600.0;
                if g.tx.is_some() || beacon {
                    self.brk.store(true, Ordering::Relaxed);
                }
            }
            out.extend(x);
            t = te;
        }
        out
    }

    fn transmit(&mut self, t0: f64, x: &[f64]) {
        self.transmit_until(t0, x, &|| false);
    }

    fn transmit_until(&mut self, t0: f64, x: &[f64], cut: &dyn Fn() -> bool) -> bool {
        if self.leaving() {
            return true;
        }
        self.sh.lock().unwrap().transmitting = true;
        let was_cut = self.air.transmit_until(t0, x, cut);
        let now = self.air.now();
        let mut g = self.sh.lock().unwrap();
        g.transmitting = false;
        g.last_tx_t = now;
        was_cut
    }

    fn idle_until(&mut self, t: f64) {
        if !self.leaving() {
            self.air.idle_until(t);
        }
    }
}

/// A beacon is due: on, nothing else waiting, nothing for us heard for 10 minutes, and the
/// interval (at least `min_minutes`) since our last transmission has passed.
fn beacon_due(sh: &Arc<Mutex<Shared>>, now: f64, min_minutes: u32) -> bool {
    let g = sh.lock().unwrap();
    let every = g.settings.beacon_min.max(min_minutes) as f64 * 60.0;
    g.settings.beacon_min > 0
        && g.tx.is_none()
        && g.queue.is_empty()
        && now - g.last_tx_t >= every
        && now - g.last_for_me_t >= 600.0
}

fn run(air: Box<dyn Air>, sh: &Arc<Mutex<Shared>>, stop: &AtomicBool) {
    let mut tap = Tap {
        row_t: f64::NEG_INFINITY,
        recent: VecDeque::new(),
        air,
        sh,
        stop,
        brk: Arc::new(AtomicBool::new(false)),
        mode: Mode::Ft8,
        spec: Spectrum::new(),
    };
    while !stop.load(Ordering::Relaxed) {
        let mode = sh.lock().unwrap().settings.mode;
        tap.mode = mode;
        tap.brk.store(false, Ordering::Relaxed);
        match mode {
            Mode::Ft8 | Mode::Ft4 | Mode::Js8 => run_slots(&mut tap, sh, stop),
            Mode::Rtty => run_rtty(&mut tap, sh, stop),
            Mode::Cw => run_cw(&mut tap, sh, stop),
            Mode::Dispatch => run_dispatch(&mut tap, sh, stop),
            Mode::Swl => run_swl(&mut tap, sh, stop),
        }
    }
}

/// FT8 and JS8: 15 s slots; FT4: 7.5 s.
fn run_slots(tap: &mut Tap, sh: &Arc<Mutex<Shared>>, stop: &AtomicBool) {
    let slot_s = tap.mode.slot_s();
    let slot_n = (slot_s * FS as f64) as usize;
    // Bounded: in real time the decoder keeps up easily; in the simulator (virtual time) this
    // keeps the engine from running ahead of it.
    let (dtx, drx) = mpsc::sync_channel::<SlotAudio>(2);
    let dsh = sh.clone();
    let dec = std::thread::spawn(move || decoder(drx, dsh));
    let mut tx_hash = ft8::CallHash::new();
    let mut t = (tap.now() / ROW_S).ceil() * ROW_S;
    let mut slot_t = (t / slot_s).floor() * slot_s;
    let mut slot = vec![0.0; slot_n];
    let mut slot_has_audio = false;
    while !stop.load(Ordering::Relaxed) {
        let settings = sh.lock().unwrap().settings.clone();
        // FT8 and JS8 share the loop; FT4's slots differ, so it starts again
        if !settings.mode.slotted() || settings.mode.slot_s() != slot_s {
            break;
        }
        tap.mode = settings.mode;
        // At a slot start: transmit if a message is due.
        if (t - slot_t).abs() < 1e-6 {
            if tap.beacon_due(0) {
                let b = match settings.mode {
                    Mode::Js8 => TxRequest {
                        text: "HB".into(),
                        auto: true,
                        hz: Some(tap.quiet_hz(500.0, 1000.0, 50.0)),
                        ..Default::default()
                    },
                    _ => TxRequest {
                        text: format!("CQ {} {}", settings.mycall, grid4(&settings.grid))
                            .trim()
                            .to_string(),
                        auto: true,
                        ..Default::default()
                    },
                };
                sh.lock().unwrap().queue.push_back(b);
            }
            let req = {
                let mut g = sh.lock().unwrap();
                if g.halt {
                    g.halt = false;
                    g.queue.clear();
                    if g.tx.take().is_some() {
                        g.events.push(Event::TxDone);
                    }
                }
                if g.tx.is_none() {
                    // automatic replies: JS8 any slot; FT8 beacons in our period
                    let ok = settings.mode == Mode::Js8
                        || is_even_in(slot_t, slot_s) == settings.tx_even;
                    if ok {
                        if let Some(q) = g.queue.pop_front() {
                            g.tx = Some(q);
                        }
                    }
                }
                g.tx.clone()
            };
            let due = req.is_some()
                && (settings.mode == Mode::Js8 || is_even_in(slot_t, slot_s) == settings.tx_even);
            if let Some(req) = req.filter(|_| due) {
                transmit(tap, sh, stop, &settings, &req, slot_t, &mut tx_hash);
                // Resume receiving at the next row boundary; the slot we are in now is partial.
                t = (tap.now() / ROW_S).ceil() * ROW_S;
                slot_t = (t / slot_s).floor() * slot_s;
                slot.iter_mut().for_each(|v| *v = 0.0);
                slot_has_audio = false;
                continue;
            }
        }
        let x = tap.capture(t, t + ROW_S);
        let off = ((t - slot_t) * FS as f64).round() as usize;
        if off < slot_n {
            let n = x.len().min(slot_n - off);
            slot[off..off + n].copy_from_slice(&x[..n]);
            slot_has_audio = true;
        }
        t += ROW_S;
        if t >= slot_t + slot_s - 1e-6 {
            if slot_has_audio {
                let mode = sh.lock().unwrap().settings.mode;
                let x = std::mem::replace(&mut slot, vec![0.0; slot_n]);
                let _ = dtx.send(SlotAudio { t: slot_t, mode, x });
            }
            slot_t += slot_s;
            slot_has_audio = false;
        }
    }
    drop(dtx);
    let _ = dec.join();
}

/// Send `req` starting in the slot at `slot_t`: every frame in consecutive slots (JS8), or the
/// one FT8 frame, repeated every other slot while `repeat` holds and the request is unchanged.
fn transmit(
    air: &mut dyn Air,
    sh: &Arc<Mutex<Shared>>,
    stop: &AtomicBool,
    s: &Settings,
    req: &TxRequest,
    slot_t: f64,
    hash: &mut ft8::CallHash,
) {
    let mut s = s.clone();
    if let Some(hz) = req.hz {
        s.tx_hz = hz;
    }
    let s = &s;
    sh.lock().unwrap().last_tx_text = req.text.clone();
    let audio = match frames(s, &req.text, hash) {
        Ok(a) => a,
        Err(e) => {
            let mut g = sh.lock().unwrap();
            g.events
                .push(Event::Error(format!("can't send \"{}\": {e}", req.text)));
            if g.tx.as_ref() == Some(req) {
                g.tx = None;
            }
            return;
        }
    };
    let mut t = slot_t;
    for (i, a) in audio.iter().enumerate() {
        {
            let mut g = sh.lock().unwrap();
            if g.halt
                || stop.load(Ordering::Relaxed)
                || g.tx.as_ref() != Some(req)
                || g.settings.mode != s.mode
            {
                g.transmitting = false;
                g.events.push(Event::TxDone);
                return;
            }
            let text = if audio.len() > 1 {
                format!("{}  [{}/{}]", req.text, i + 1, audio.len())
            } else {
                req.text.clone()
            };
            g.events.push(Event::Tx {
                t,
                mode: s.mode,
                hz: s.tx_hz,
                text,
                auto: req.auto,
            });
        }
        air.transmit(t + TX_DELAY_S, a);
        t += s.mode.slot_s();
    }
    let mut g = sh.lock().unwrap();
    g.transmitting = false;
    // FT8 repeat: the request stays, and goes again in our next period; the slots between are
    // received as usual, so answers are heard (and auto-sequencing can follow them)
    let again = req.repeat && s.mode.is_ftx() && !g.halt;
    if !again && g.tx.as_ref() == Some(req) {
        g.tx = None;
    }
    g.events.push(Event::TxDone);
}

/// Send a whole RTTY or CW text, which can take minutes: Halt TX (or stopping the radio) cuts it
/// off. `halt` stays set, for the mode's loop to clear what is waiting.
fn send_text(tap: &mut Tap, sh: &Arc<Mutex<Shared>>, stop: &AtomicBool, t0: f64, a: &[f64]) {
    let cut = || stop.load(Ordering::Relaxed) || sh.lock().unwrap().halt;
    let was_cut = tap.transmit_until(t0, a, &cut);
    let mut g = sh.lock().unwrap();
    if was_cut {
        g.events
            .push(Event::Note("stopped before the end of the text".into()));
    }
    g.events.push(Event::TxDone);
}

/// RTTY: continuous; `tx_hz` is the centre of the signal (mark 85 Hz above, space below) for
/// receiving and sending alike.
fn run_rtty(tap: &mut Tap, sh: &Arc<Mutex<Shared>>, stop: &AtomicBool) {
    // the tones for receiving and sending: centre `tx_hz`, mark above unless reversed
    let params = |sh: &Arc<Mutex<Shared>>| {
        let g = sh.lock().unwrap();
        let p = rtty::Params::usb(g.settings.tx_hz);
        if g.settings.rtty_rev {
            p.reversed()
        } else {
            p
        }
    };
    let mut rx = rtty::Rx::new(params(sh));
    let mut t = (tap.now() / ROW_S).ceil() * ROW_S;
    while !stop.load(Ordering::Relaxed) && sh.lock().unwrap().settings.mode == Mode::Rtty {
        if tap.beacon_due(0) {
            let me = sh.lock().unwrap().settings.mycall.clone();
            sh.lock().unwrap().queue.push_back(TxRequest {
                text: format!("CQ CQ CQ DE {me} {me} {me} PSE K"),
                auto: true,
                ..Default::default()
            });
        }
        let req = {
            let mut g = sh.lock().unwrap();
            if g.halt {
                g.halt = false;
                g.tx = None;
                g.queue.clear();
            }
            g.tx.take().or_else(|| g.queue.pop_front())
        };
        if let Some(req) = req {
            let p = params(sh);
            let c = p.center();
            sh.lock().unwrap().last_tx_text = req.text.clone();
            let text = format!("\n{}\n", req.text.trim());
            let a = rtty::modulate(&text, &p, 0.5);
            let t0 = tap.now() + 0.3;
            sh.lock().unwrap().events.push(Event::Tx {
                t: t0,
                mode: Mode::Rtty,
                hz: c,
                text: req.text.clone(),
                auto: req.auto,
            });
            send_text(tap, sh, stop, t0, &a);
            t = (tap.now() / ROW_S).ceil() * ROW_S;
            rx = rtty::Rx::new(p);
            continue;
        }
        let p = params(sh);
        if (rx.p.mark_hz - p.mark_hz).abs() > 0.5 || (rx.p.space_hz - p.space_hz).abs() > 0.5 {
            rx = rtty::Rx::new(p);
        }
        let x = tap.capture(t, t + ROW_S);
        t += ROW_S;
        let text = rx.push(&x);
        if !text.is_empty() {
            sh.lock().unwrap().events.push(Event::Text(text));
        }
    }
}

/// CW: continuous; `tx_hz` is the tone, for receiving and sending (keyed audio through the
/// transmitter's upper sideband, so the carrier is at dial + `tx_hz`).
fn run_cw(tap: &mut Tap, sh: &Arc<Mutex<Shared>>, stop: &AtomicBool) {
    let hz = |sh: &Arc<Mutex<Shared>>| sh.lock().unwrap().settings.tx_hz;
    let mut rx = cw::Rx::new(hz(sh));
    let mut t = (tap.now() / ROW_S).ceil() * ROW_S;
    while !stop.load(Ordering::Relaxed) && sh.lock().unwrap().settings.mode == Mode::Cw {
        if tap.beacon_due(0) {
            let me = sh.lock().unwrap().settings.mycall.clone();
            sh.lock().unwrap().queue.push_back(TxRequest {
                text: format!("CQ CQ CQ DE {me} {me} K"),
                auto: true,
                ..Default::default()
            });
        }
        let req = {
            let mut g = sh.lock().unwrap();
            if g.halt {
                g.halt = false;
                g.tx = None;
                g.queue.clear();
            }
            g.tx.take().or_else(|| g.queue.pop_front())
        };
        if let Some(req) = req {
            let (f, wpm) = {
                let g = sh.lock().unwrap();
                (g.settings.tx_hz, g.settings.cw_wpm)
            };
            let a = cw::modulate(&req.text, f, wpm);
            if a.is_empty() {
                sh.lock().unwrap().events.push(Event::Error(format!(
                    "nothing to send in Morse: \"{}\"",
                    req.text
                )));
                continue;
            }
            sh.lock().unwrap().last_tx_text = req.text.clone();
            let t0 = tap.now() + 0.3;
            sh.lock().unwrap().events.push(Event::Tx {
                t: t0,
                mode: Mode::Cw,
                hz: f,
                text: req.text.clone(),
                auto: req.auto,
            });
            send_text(tap, sh, stop, t0, &a);
            t = (tap.now() / ROW_S).ceil() * ROW_S;
            rx = cw::Rx::new(f);
            continue;
        }
        let f = hz(sh);
        if (rx.hz - f).abs() > 0.5 {
            rx = cw::Rx::new(f);
        }
        let x = tap.capture(t, t + ROW_S);
        t += ROW_S;
        let text = rx.push(&x);
        let mut g = sh.lock().unwrap();
        g.cw_rx_wpm = rx.wpm();
        if !text.is_empty() {
            g.events.push(Event::Text(text));
        }
    }
}

/// SWL: receive only. The waterfall runs and the audio can be recorded; anything asked to be
/// sent is refused.
fn run_swl(tap: &mut Tap, sh: &Arc<Mutex<Shared>>, stop: &AtomicBool) {
    let mut t = (tap.now() / ROW_S).ceil() * ROW_S;
    while !stop.load(Ordering::Relaxed) && sh.lock().unwrap().settings.mode == Mode::Swl {
        {
            let mut g = sh.lock().unwrap();
            g.halt = false;
            g.queue.clear();
            if g.tx.take().is_some() {
                g.events
                    .push(Event::Error("SWL is receive only: nothing sent".into()));
                g.events.push(Event::TxDone);
            }
        }
        // the Tap writes the recording and the waterfall as it captures
        let _ = tap.capture(t, t + ROW_S);
        t += ROW_S;
    }
}

/// Dispatch: the station of spec 8.5 on 30 s slots. A request "CALL text" sends `text` to CALL
/// over an ALE link; anything else is sent as a bulletin to all.
fn run_dispatch(tap: &mut Tap, sh: &Arc<Mutex<Shared>>, stop: &AtomicBool) {
    let me = sh.lock().unwrap().settings.mycall.clone();
    let brk = tap.brk.clone();
    let mode_left = |sh: &Arc<Mutex<Shared>>| {
        stop.load(Ordering::Relaxed) || sh.lock().unwrap().settings.mode != Mode::Dispatch
    };
    // stations heard recently: (call, UTC); and when each held message was last tried
    let heard: Mutex<Vec<(String, f64)>> = Mutex::new(Vec::new());
    let mut tried: std::collections::HashMap<u32, f64> = std::collections::HashMap::new();
    let push = |t: f64, e: &station::Event| {
        let mut g = sh.lock().unwrap();
        g.events.push(Event::Station { t, ev: e.clone() });
        let from = match e {
            station::Event::HeardShort { desc, .. } => desc.split_whitespace().nth(1),
            station::Event::HeardData { from, .. } => Some(from.as_str()),
            _ => None,
        };
        if let Some(f) = from {
            let mut h = heard.lock().unwrap();
            h.retain(|(c, _)| c != f);
            h.push((f.to_string(), t));
            // a station we hold a message for: stop listening at the end of this slot
            if g.settings.forward
                && f != me
                && g.inbox
                    .waiting_for(f)
                    .iter()
                    .any(|m| !m.to.eq_ignore_ascii_case(&me))
            {
                brk.store(true, Ordering::Relaxed);
            }
        }
        match e {
            station::Event::HeardShort { desc, .. }
                if desc.contains(&format!("> {me} ")) && !desc.starts_with("SOUND") =>
            {
                g.last_for_me_t = t;
            }
            station::Event::Message { from, text } => {
                g.last_for_me_t = t;
                // "TO:CALL text" (or "MSG TO:CALL text"): held for CALL (SPEC.md 8.13)
                let held = text
                    .strip_prefix("MSG ")
                    .unwrap_or(text)
                    .strip_prefix("TO:")
                    .and_then(|r| r.trim_start().split_once(' '))
                    .filter(|(c, rest)| is_call(c) && !rest.trim().is_empty());
                let id = match held {
                    Some((call, rest)) => g.inbox.store(t, "DISPATCH", from, call, rest.trim()),
                    None => g.inbox.store(t, "DISPATCH", from, &me, text),
                };
                if let Some((call, _)) = held {
                    g.events.push(Event::Note(format!(
                        "message {id} from {from} held for {call}"
                    )));
                }
            }
            _ => {}
        }
    };
    let mut st = match station::Station::new(Box::new(&mut *tap), &me, false, &push) {
        Ok(s) => s,
        Err(e) => {
            sh.lock()
                .unwrap()
                .events
                .push(Event::Error(format!("Dispatch: {e}; set your callsign")));
            while !mode_left(sh) {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            return;
        }
    };
    while !mode_left(sh) {
        brk.store(false, Ordering::Relaxed);
        let (settings, req) = {
            let mut g = sh.lock().unwrap();
            if g.halt {
                g.halt = false;
                g.tx = None;
            }
            (g.settings.clone(), g.tx.take())
        };
        let now = st.air.now();
        if req.is_none() && beacon_due(sh, now, 60) {
            // SOUND at most once an hour (SPEC.md 8.7)
            sh.lock()
                .unwrap()
                .events
                .push(Event::Note("SOUND beacon (automatic)".into()));
            st.sound();
            continue;
        }
        if req.is_none() && settings.forward {
            // a station we hold a message for was heard in the last 10 minutes
            let recent: Vec<String> = heard
                .lock()
                .unwrap()
                .iter()
                .filter(|(_, t)| now - t < 600.0)
                .map(|(c, _)| c.clone())
                .collect();
            let job = {
                let g = sh.lock().unwrap();
                recent.iter().find_map(|c| {
                    g.inbox
                        .waiting_for(c)
                        .into_iter()
                        .find(|m| {
                            !m.to.eq_ignore_ascii_case(&me)
                                && tried.get(&m.id).is_none_or(|&t| now - t > 1800.0)
                        })
                        .map(|m| (m.id, m.to.clone(), format!("{} DE {}", m.text, m.from)))
                })
            };
            if let Some((id, to, text)) = job {
                tried.insert(id, now);
                sh.lock().unwrap().events.push(Event::Note(format!(
                    "forwarding message {id} to {to} (automatic)"
                )));
                if let Ok(Outcome::Delivered) =
                    st.send(&to, &text, Priority::Routine, settings.check)
                {
                    sh.lock()
                        .unwrap()
                        .inbox
                        .set_state(id, crate::inbox::State::Delivered);
                }
                continue;
            }
        }
        let Some(req) = req else {
            st.listen(settings.answer, None, &brk);
            continue;
        };
        let text = req.text.trim().to_ascii_uppercase();
        let (to, rest) = text.split_once(' ').unwrap_or((&text, ""));
        let r = if is_call(to) && !rest.trim().is_empty() {
            st.send(to, rest.trim(), Priority::Routine, settings.check)
                .map(|o| format!("message to {to}: {o:?}"))
        } else {
            let body = if to == "@ALL" {
                rest.trim()
            } else {
                text.as_str()
            };
            st.bulletin(body, 2, settings.check)
                .map(|n| format!("bulletin sent ({n} frames)"))
        };
        let mut g = sh.lock().unwrap();
        g.events.push(match r {
            Ok(s) => Event::Note(s),
            Err(e) => Event::Error(format!("Dispatch: {e}")),
        });
        g.events.push(Event::TxDone);
    }
}

/// Does this word look like a callsign (letters and at least one digit, optional /suffix)?
pub fn is_call(w: &str) -> bool {
    let base = w.split('/').max_by_key(|p| p.len()).unwrap_or("");
    (3..=11).contains(&w.len())
        && base.chars().any(|c| c.is_ascii_digit())
        && base.chars().any(|c| c.is_ascii_alphabetic())
        && w.chars().all(|c| c.is_ascii_alphanumeric() || c == '/')
        && !is_grid(w)
        && w != "RR73"
}

/// A 4-character Maidenhead locator (not RR73, which is a reply).
pub fn is_grid(w: &str) -> bool {
    let b = w.as_bytes();
    b.len() == 4
        && (b'A'..=b'R').contains(&b[0])
        && (b'A'..=b'R').contains(&b[1])
        && b[2].is_ascii_digit()
        && b[3].is_ascii_digit()
        && w != "RR73"
}

/// The 4-character square of a locator: all that FT8 and FT4 messages, and JS8 heartbeats and
/// CQs, can carry.
pub fn grid4(grid: &str) -> String {
    grid.trim()
        .chars()
        .take(4)
        .collect::<String>()
        .to_ascii_uppercase()
}

fn report(snr_db: f64) -> String {
    format!("{:+03}", snr_db.round().clamp(-30.0, 49.0) as i32)
}

/// The usual next FT8 message after hearing `text` (heard at `snr_db`), as WSJT-X's
/// double-click: answer a CQ with a grid, a grid with a report, a report with R+report, R+report
/// with RR73, RR73/RRR with 73; a QSO between others is answered as a call to the sender.
/// Returns (the other station, the message), or None (our own message, 73, nothing to reply).
pub fn ft8_reply(text: &str, mycall: &str, mygrid: &str, snr_db: f64) -> Option<(String, String)> {
    let me = mycall.trim().to_ascii_uppercase();
    let grid = grid4(mygrid);
    let w: Vec<&str> = text.split_whitespace().collect();
    let first = *w.first()?;
    let msg = |dx: &str, tail: String| {
        Some((
            dx.to_string(),
            format!("{dx} {me} {tail}").trim().to_string(),
        ))
    };
    if first == "CQ" {
        let dx = w[1..].iter().find(|x| is_call(x))?;
        if *dx == me {
            return None;
        }
        return msg(dx, grid);
    }
    let dx = *w.get(1)?;
    if !is_call(dx) || dx == me {
        return None;
    }
    if first != me {
        // a QSO between others: call the sender
        return msg(dx, grid);
    }
    let last = w.get(2).copied().unwrap_or("");
    if is_grid(last) || last.is_empty() {
        msg(dx, report(snr_db))
    } else if last.starts_with("R+") || last.starts_with("R-") {
        msg(dx, "RR73".into())
    } else if last.starts_with('+') || last.starts_with('-') {
        msg(dx, format!("R{}", report(snr_db)))
    } else if last == "RR73" || last == "RRR" {
        msg(dx, "73".into())
    } else {
        None
    }
}

/// The sender of a JS8 message as JS8Call shows it ("K1ABC: ..."), to address a reply.
pub fn js8_sender(text: &str) -> Option<String> {
    let (call, _) = text.split_once(':')?;
    let call = call.trim();
    (is_call(call) || js8::message::is_target(call)).then(|| call.to_string())
}

/// The addressee of a JS8 message ("K1ABC: @NORFOLK HELLO" -> "@NORFOLK").
pub fn js8_addressee(text: &str) -> Option<String> {
    let (_, rest) = text.split_once(':')?;
    let to = rest.split_whitespace().next()?;
    js8::message::is_target(to).then(|| to.to_string())
}

/// What to send after clicking a heard JS8 message: an SNR report if it asked us (or one of our
/// groups) "SNR?", otherwise the sender's call ready for a directed message.
pub fn js8_reply(text: &str, mycall: &str, groups: &[String], snr_db: f64) -> Option<String> {
    let from = js8_sender(text)?;
    let me = mycall.trim().to_ascii_uppercase();
    if from == me {
        return None;
    }
    let to = js8_addressee(text).unwrap_or_default();
    let ours = to == me || to == "@ALLCALL" || groups.contains(&to);
    let (_, rest) = text.split_once(':')?;
    let cmd = rest.trim().strip_prefix(&to).unwrap_or("").trim();
    if ours && (cmd == "SNR?" || cmd == "?") {
        return Some(format!("{from} SNR {}", report(snr_db)));
    }
    Some(format!("{from} "))
}

/// Groups that ship with JS8Call (they have short codes, so a directed message to them is one
/// frame).
pub const JS8_GROUPS: &[&str] = &[
    "@ALLCALL", "@JS8NET", "@HB", "@CQ", "@QSO", "@APRSIS", "@RAGCHEW", "@EMCOMM", "@ARES",
    "@RACES", "@MARS", "@AMRRON", "@SKYWARN", "@POTA", "@SOTA", "@IOTA", "@NET", "@NTS", "@DX/NA",
    "@DX/EU", "@DX/SA", "@DX/AS", "@DX/AF", "@DX/OC",
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::Ether;
    use dispatch_core::channel::preset;
    use std::time::{Duration, Instant};

    fn settings(mode: Mode, call: &str, even: bool) -> Settings {
        Settings {
            mode,
            mycall: call.into(),
            grid: "FM16".into(),
            tx_hz: 1200.0,
            tx_even: even,
            answer: true,
            check: false,
            ..Settings::default()
        }
    }

    /// Wait (real time) for events from `sh` until `done` says so, or panic after `secs`.
    fn wait_for(
        sh: &Arc<Mutex<Shared>>,
        secs: u64,
        mut done: impl FnMut(&[Event]) -> bool,
    ) -> Vec<Event> {
        let t0 = Instant::now();
        let mut all = Vec::new();
        loop {
            all.extend(std::mem::take(&mut sh.lock().unwrap().events));
            if done(&all) {
                return all;
            }
            assert!(t0.elapsed().as_secs() < secs, "timed out; events: {all:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn heard(ev: &[Event]) -> Vec<&Heard> {
        ev.iter()
            .filter_map(|e| match e {
                Event::Decode(h) => Some(h),
                _ => None,
            })
            .collect()
    }

    /// Two engines on a clean channel (the receivers themselves are tested on fading elsewhere).
    fn pair(mode: Mode) -> (Engine, Engine) {
        pair_snr(mode, -8.0)
    }

    fn pair_snr(mode: Mode, snr_db: f64) -> (Engine, Engine) {
        let ether = Ether::new(2, &preset("awgn").unwrap(), snr_db, 600.0, 7);
        let (a, b) = (ether.air(0), ether.air(1));
        let ea = Engine::start(
            move || Ok(Box::new(a) as Box<dyn Air>),
            settings(mode, "K1ABC", true),
        );
        let eb = Engine::start(
            move || Ok(Box::new(b) as Box<dyn Air>),
            settings(mode, "KQ4TGD", false),
        );
        (ea, eb)
    }

    #[test]
    fn ft4_cq_is_heard_in_its_period() {
        let (ea, eb) = pair(Mode::Ft4);
        ea.shared().lock().unwrap().tx = Some(TxRequest {
            text: "CQ K1ABC FN42".into(),
            repeat: false,
            ..Default::default()
        });
        let ev = wait_for(&eb.shared(), 120, |e| !heard(e).is_empty());
        let h = heard(&ev)[0];
        assert_eq!(h.text, "CQ K1ABC FN42");
        assert_eq!(h.mode, Mode::Ft4);
        assert!((h.freq_hz - 1200.0).abs() < 11.0, "{h:?}");
        assert!(h.dt_s.abs() < 0.2, "{h:?}");
        // sent in an even 7.5 s period (K1ABC transmits even)
        assert!(is_even_in(h.t, FT4_SLOT_S), "{h:?}");
    }

    #[test]
    fn cw_text_is_received() {
        let (ea, eb) = pair_snr(Mode::Cw, 5.0);
        ea.shared().lock().unwrap().settings.cw_wpm = 25.0;
        ea.shared().lock().unwrap().tx = Some(TxRequest {
            text: "CQ CQ DE K1ABC K1ABC K".into(),
            ..Default::default()
        });
        let mut got = String::new();
        wait_for(&eb.shared(), 120, |e| {
            got = e
                .iter()
                .filter_map(|e| match e {
                    Event::Text(t) => Some(t.as_str()),
                    _ => None,
                })
                .collect();
            got.contains("K1ABC K1ABC K")
        });
        assert!(got.contains("DE K1ABC K1ABC K"), "{got:?}");
        let wpm = eb.shared().lock().unwrap().cw_rx_wpm;
        assert!((wpm - 25.0).abs() < 6.0, "{wpm}");
    }

    #[test]
    fn swl_never_transmits_and_records() {
        let (ea, _eb) = pair_snr(Mode::Swl, 10.0);
        let p = std::env::temp_dir().join(format!("dispatch-swl-{}.wav", std::process::id()));
        let r = Arc::new(Recorder::create(&p).unwrap());
        {
            let sh = ea.shared();
            let mut g = sh.lock().unwrap();
            g.settings.rec = Some(r.clone());
            g.tx = Some(TxRequest {
                text: "CQ".into(),
                ..Default::default()
            });
        }
        let ev = wait_for(&ea.shared(), 60, |e| e.contains(&Event::TxDone));
        assert!(!ev.iter().any(|e| matches!(e, Event::Tx { .. })), "{ev:?}");
        assert!(ev.iter().any(|e| matches!(e, Event::Error(_))));
        let t0 = Instant::now();
        while r.seconds() < 2.0 {
            assert!(t0.elapsed().as_secs() < 60, "nothing recorded");
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn ft8_cq_is_heard() {
        let (ea, eb) = pair(Mode::Ft8);
        ea.shared().lock().unwrap().tx = Some(TxRequest {
            text: "CQ K1ABC FN42".into(),
            repeat: false,
            ..Default::default()
        });
        let ev = wait_for(&eb.shared(), 120, |e| !heard(e).is_empty());
        let h = heard(&ev)[0];
        assert_eq!(h.text, "CQ K1ABC FN42");
        assert!((h.freq_hz - 1200.0).abs() < 4.0, "{h:?}");
        assert!(is_even(h.t), "sent in an even period");
        let ea_ev = wait_for(&ea.shared(), 60, |e| e.contains(&Event::TxDone));
        assert!(matches!(&ea_ev[0], Event::Tx { text, .. } if text == "CQ K1ABC FN42"));
        assert!(ea.shared().lock().unwrap().tx.is_none());
        // the waterfall kept running at the receiver
        assert!(eb.shared().lock().unwrap().rows.len() > 10);
    }

    #[test]
    fn ft8_reply_goes_in_the_odd_period() {
        let (ea, eb) = pair(Mode::Ft8);
        eb.shared().lock().unwrap().tx = Some(TxRequest {
            text: "K1ABC KQ4TGD FM16".into(),
            repeat: false,
            ..Default::default()
        });
        let ev = wait_for(&ea.shared(), 120, |e| !heard(e).is_empty());
        let h = heard(&ev)[0];
        assert_eq!(h.text, "K1ABC KQ4TGD FM16");
        assert!(!is_even(h.t));
    }

    #[test]
    fn js8_directed_message_arrives_frame_by_frame() {
        let (ea, eb) = pair(Mode::Js8);
        ea.shared().lock().unwrap().tx = Some(TxRequest {
            text: "KQ4TGD GOOD EVENING FROM THE SIM".into(),
            repeat: false,
            ..Default::default()
        });
        let n = frames(
            &settings(Mode::Js8, "K1ABC", true),
            "KQ4TGD GOOD EVENING FROM THE SIM",
            &mut ft8::CallHash::new(),
        )
        .unwrap()
        .len();
        assert!(n >= 2);
        let ev = wait_for(&eb.shared(), 240, |e| heard(e).len() >= n);
        let h = heard(&ev);
        let text: String = h.iter().map(|h| h.text.as_str()).collect();
        assert_eq!(text, "K1ABC: KQ4TGD GOOD EVENING FROM THE SIM ");
        assert_eq!(
            h[0].itype & js8::message::TYPE_FIRST,
            js8::message::TYPE_FIRST
        );
        // consecutive slots
        for w in h.windows(2) {
            assert!((w[1].t - w[0].t - SLOT_S).abs() < 1e-6);
        }
    }

    #[test]
    fn halt_stops_a_repeating_cq() {
        let (ea, _eb) = pair(Mode::Ft8);
        let sh = ea.shared();
        sh.lock().unwrap().tx = Some(TxRequest {
            text: "CQ K1ABC FN42".into(),
            repeat: true,
            ..Default::default()
        });
        wait_for(&sh, 60, |e| {
            e.iter().filter(|e| matches!(e, Event::Tx { .. })).count() >= 2
        });
        sh.lock().unwrap().halt = true;
        wait_for(&sh, 60, |e| e.contains(&Event::TxDone));
        assert!(sh.lock().unwrap().tx.is_none());
    }

    /// A radio in real time that hears silence and can stop partway through sending.
    struct RealTime {
        t0: Instant,
        /// Seconds sent, for each transmission.
        sent: Arc<Mutex<Vec<f64>>>,
    }

    impl Air for RealTime {
        fn now(&self) -> f64 {
            self.t0.elapsed().as_secs_f64()
        }
        fn capture(&mut self, t0: f64, t1: f64) -> Vec<f64> {
            self.idle_until(t1);
            vec![0.0; ((t1 - t0) * FS as f64).round() as usize]
        }
        fn transmit(&mut self, t0: f64, x: &[f64]) {
            self.transmit_until(t0, x, &|| false);
        }
        fn transmit_until(&mut self, t0: f64, x: &[f64], cut: &dyn Fn() -> bool) -> bool {
            let end = t0 + x.len() as f64 / FS as f64;
            let mut was_cut = false;
            while self.now() < end && !was_cut {
                std::thread::sleep(Duration::from_millis(5));
                was_cut = cut();
            }
            self.sent.lock().unwrap().push(self.now() - t0);
            was_cut
        }
        fn idle_until(&mut self, t: f64) {
            std::thread::sleep(Duration::from_secs_f64((t - self.now()).max(0.0)));
        }
    }

    #[test]
    fn halt_cuts_off_rtty_and_cw() {
        for mode in [Mode::Rtty, Mode::Cw] {
            let sent = Arc::new(Mutex::new(Vec::new()));
            let s2 = sent.clone();
            let mut e = Engine::start(
                move || {
                    Ok(Box::new(RealTime {
                        t0: Instant::now(),
                        sent: s2,
                    }) as Box<dyn Air>)
                },
                settings(mode, "K1ABC", true),
            );
            let sh = e.shared();
            let req = |text: String| {
                Some(TxRequest {
                    text,
                    ..Default::default()
                })
            };
            let long = "THE QUICK BROWN FOX ".repeat(20); // over a minute in either mode
            let sending = |sh: &Arc<Mutex<Shared>>| {
                let t = Instant::now();
                while !sh.lock().unwrap().transmitting {
                    assert!(t.elapsed().as_secs() < 20, "{mode:?} never started");
                    std::thread::sleep(Duration::from_millis(5));
                }
                std::thread::sleep(Duration::from_millis(600));
            };
            sh.lock().unwrap().tx = req(long.clone());
            sending(&sh);
            // more waiting behind it: halting clears that too
            {
                let mut g = sh.lock().unwrap();
                g.tx = req("SECOND".into());
                g.queue.push_back(req("THIRD".into()).unwrap());
                g.halt = true;
            }
            let ev = wait_for(&sh, 10, |e| e.contains(&Event::TxDone));
            assert!(ev.iter().any(|e| matches!(e, Event::Note(_))), "{ev:?}");
            let t = Instant::now();
            while sh.lock().unwrap().halt {
                assert!(t.elapsed().as_secs() < 10, "{mode:?}: halt not taken up");
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(sh.lock().unwrap().tx.is_none());
            assert!(sh.lock().unwrap().queue.is_empty());
            assert_eq!(sent.lock().unwrap().len(), 1, "{mode:?}");
            // the next text goes out whole
            sh.lock().unwrap().tx = req("E".into());
            let ev = wait_for(&sh, 20, |e| e.contains(&Event::TxDone));
            assert!(!ev.iter().any(|e| matches!(e, Event::Note(_))), "{ev:?}");
            // and stopping the radio cuts one off as well
            sh.lock().unwrap().tx = req(long.clone());
            sending(&sh);
            e.stop();
            let sent = sent.lock().unwrap();
            assert_eq!(sent.len(), 3, "{mode:?}");
            assert!(sent[0] < 10.0 && sent[2] < 10.0, "{mode:?}: {sent:?}");
        }
    }

    #[test]
    fn rtty_text_is_received() {
        let (ea, eb) = pair_snr(Mode::Rtty, 10.0);
        ea.shared().lock().unwrap().tx = Some(TxRequest {
            text: "CQ CQ DE K1ABC K1ABC PSE K".into(),
            repeat: false,
            ..Default::default()
        });
        let mut got = String::new();
        wait_for(&eb.shared(), 120, |e| {
            got = e
                .iter()
                .filter_map(|e| match e {
                    Event::Text(t) => Some(t.as_str()),
                    _ => None,
                })
                .collect();
            got.contains("PSE K")
        });
        assert!(got.contains("CQ CQ DE K1ABC K1ABC PSE K"), "{got:?}");
        let ev = wait_for(&ea.shared(), 60, |e| e.contains(&Event::TxDone));
        assert!(matches!(
            &ev[0],
            Event::Tx {
                mode: Mode::Rtty,
                ..
            }
        ));
    }

    #[test]
    fn dispatch_message_over_an_ale_link() {
        let (ea, eb) = pair_snr(Mode::Dispatch, -10.0);
        ea.shared().lock().unwrap().tx = Some(TxRequest {
            text: "KQ4TGD HELLO FROM THE SIM".into(),
            repeat: false,
            ..Default::default()
        });
        let ev = wait_for(&eb.shared(), 300, |e| {
            e.iter().any(|e| {
                matches!(
                    e,
                    Event::Station {
                        ev: station::Event::Message { .. },
                        ..
                    }
                )
            })
        });
        let msg = ev.iter().find_map(|e| match e {
            Event::Station {
                ev: station::Event::Message { from, text },
                ..
            } => Some((from.clone(), text.clone())),
            _ => None,
        });
        assert_eq!(msg, Some(("K1ABC".into(), "HELLO FROM THE SIM".into())));
        let ev = wait_for(&ea.shared(), 300, |e| e.contains(&Event::TxDone));
        assert!(
            ev.contains(&Event::Note("message to KQ4TGD: Delivered".into())),
            "{ev:?}"
        );
    }

    #[test]
    fn dispatch_bulletin_and_mode_switch() {
        let (ea, eb) = pair_snr(Mode::Dispatch, -10.0);
        ea.shared().lock().unwrap().tx = Some(TxRequest {
            text: "NET TONIGHT AT 8".into(),
            repeat: false,
            ..Default::default()
        });
        let ev = wait_for(&eb.shared(), 300, |e| {
            e.iter().any(|e| {
                matches!(
                    e,
                    Event::Station {
                        ev: station::Event::HeardData { .. },
                        ..
                    }
                )
            })
        });
        assert!(ev.iter().any(|e| matches!(e,
            Event::Station { ev: station::Event::HeardData { from, to: None, text, .. }, .. }
                if from == "K1ABC" && text == "NET TONIGHT AT 8")));
        // switching mode hands the radio to FT8 again
        let sh = eb.shared();
        sh.lock().unwrap().settings.mode = Mode::Ft8;
        ea.shared().lock().unwrap().settings.mode = Mode::Ft8;
        ea.shared().lock().unwrap().tx = Some(TxRequest {
            text: "CQ K1ABC FN42".into(),
            repeat: false,
            ..Default::default()
        });
        let ev = wait_for(&sh, 300, |e| !heard(e).is_empty());
        assert_eq!(heard(&ev)[0].text, "CQ K1ABC FN42");
    }

    /// With the channel check on (the default), a bulletin waits for two clear slots and then
    /// goes out.
    #[test]
    fn dispatch_bulletin_with_channel_check() {
        let (ea, _eb) = pair_snr(Mode::Dispatch, -10.0);
        ea.shared().lock().unwrap().settings.check = true;
        ea.shared().lock().unwrap().tx = Some(TxRequest {
            text: "NET TONIGHT AT 8".into(),
            repeat: false,
            ..Default::default()
        });
        let ev = wait_for(&ea.shared(), 300, |e| e.iter().any(|e| matches!(e, Event::TxDone)));
        let sent = ev
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    Event::Station {
                        ev: station::Event::Sent(_),
                        ..
                    }
                )
            })
            .count();
        assert_eq!(sent, 2, "{ev:?}");
    }

    fn engines(mode: Mode, calls: &[&str], snr_db: f64) -> Vec<Engine> {
        let ether = Ether::new(calls.len(), &preset("awgn").unwrap(), snr_db, 600.0, 11);
        calls
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let air = ether.air(i);
                Engine::start(
                    move || Ok(Box::new(air) as Box<dyn Air>),
                    settings(mode, c, i % 2 == 0),
                )
            })
            .collect()
    }

    fn js8_msgs(ev: &[Event]) -> Vec<&Js8Msg> {
        ev.iter()
            .filter_map(|e| match e {
                Event::Js8(m) => Some(m),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn js8_auto_reply_and_stored_message() {
        let e = engines(Mode::Js8, &["K1ABC", "KQ4TGD"], -5.0);
        e[1].shared().lock().unwrap().settings.auto_reply = true;
        e[0].shared().lock().unwrap().tx = Some(TxRequest {
            text: "KQ4TGD SNR?".into(),
            ..Default::default()
        });
        let ev = wait_for(&e[0].shared(), 300, |ev| {
            js8_msgs(ev)
                .iter()
                .any(|m| m.from == "KQ4TGD" && m.cmd == " SNR")
        });
        let m = js8_msgs(&ev)
            .into_iter()
            .find(|m| m.from == "KQ4TGD")
            .unwrap();
        assert_eq!(m.to.as_deref(), Some("K1ABC"));
        assert!(m.num.is_some());
        // a message left for W1AW is stored and acknowledged
        e[0].shared().lock().unwrap().tx = Some(TxRequest {
            text: "KQ4TGD MSG TO:W1AW NET MOVED TO 7.104".into(),
            ..Default::default()
        });
        wait_for(&e[0].shared(), 300, |ev| {
            js8_msgs(ev)
                .iter()
                .any(|m| m.from == "KQ4TGD" && m.cmd == " ACK")
        });
        let sh = e[1].shared();
        let g = sh.lock().unwrap();
        let w = g.inbox.waiting_for("W1AW");
        assert_eq!(w.len(), 1);
        assert_eq!(
            (w[0].from.as_str(), w[0].text.as_str()),
            ("K1ABC", "NET MOVED TO 7.104")
        );
    }

    #[test]
    fn ft8_auto_sequence_answers_a_caller() {
        let e = engines(Mode::Ft8, &["K1ABC", "KQ4TGD"], -8.0);
        e[0].shared().lock().unwrap().settings.auto_seq = true;
        e[0].shared().lock().unwrap().tx = Some(TxRequest {
            text: "CQ K1ABC FN42".into(),
            repeat: true,
            ..Default::default()
        });
        // KQ4TGD answers in the odd period
        e[1].shared().lock().unwrap().tx = Some(TxRequest {
            text: "K1ABC KQ4TGD FM16".into(),
            ..Default::default()
        });
        let ev = wait_for(&e[1].shared(), 300, |ev| {
            heard(ev).iter().any(|h| h.text.starts_with("KQ4TGD K1ABC"))
        });
        let h = heard(&ev)
            .into_iter()
            .find(|h| h.text.starts_with("KQ4TGD K1ABC"))
            .unwrap();
        assert!(h.text.starts_with("KQ4TGD K1ABC -") || h.text.starts_with("KQ4TGD K1ABC +"));
        let ev = wait_for(&e[0].shared(), 60, |ev| {
            ev.iter().any(|e| matches!(e, Event::AutoTx { .. }))
        });
        assert!(ev.iter().any(|e| matches!(e, Event::Tx { auto: true, .. })));
    }

    #[test]
    fn js8_heartbeat_beacon_in_the_hb_band() {
        let e = engines(Mode::Js8, &["K1ABC", "KQ4TGD"], -5.0);
        e[0].shared().lock().unwrap().settings.beacon_min = 10;
        let ev = wait_for(&e[1].shared(), 300, |ev| {
            js8_msgs(ev).iter().any(|m| m.heartbeat)
        });
        let m = js8_msgs(&ev).into_iter().find(|m| m.heartbeat).unwrap();
        assert_eq!(m.from, "K1ABC");
        assert!((500.0..=1000.0).contains(&m.freq_hz), "{}", m.freq_hz);
    }

    #[test]
    fn dispatch_store_and_forward() {
        // A leaves a message for C with B; B forwards it when it hears C
        let e = engines(Mode::Dispatch, &["K1ABC", "W1AW", "KQ4TGD"], -5.0);
        for x in &e {
            let sh = x.shared();
            let mut g = sh.lock().unwrap();
            g.settings.answer = true;
            g.settings.check = false;
        }
        e[1].shared().lock().unwrap().settings.forward = true;
        e[0].shared().lock().unwrap().tx = Some(TxRequest {
            text: "W1AW TO:KQ4TGD MEET AT THE CLUB 1900".into(),
            ..Default::default()
        });
        wait_for(&e[1].shared(), 600, |ev| {
            ev.iter()
                .any(|e| matches!(e, Event::Note(n) if n.contains("held for KQ4TGD")))
        });
        // C makes itself heard
        e[2].shared().lock().unwrap().tx = Some(TxRequest {
            text: "QRV ON 7.084".into(),
            ..Default::default()
        });
        let ev = wait_for(&e[2].shared(), 900, |ev| {
            ev.iter().any(|e| {
                matches!(
                    e,
                    Event::Station {
                        ev: station::Event::Message { .. },
                        ..
                    }
                )
            })
        });
        let got = ev.iter().find_map(|e| match e {
            Event::Station {
                ev: station::Event::Message { from, text },
                ..
            } => Some((from.clone(), text.clone())),
            _ => None,
        });
        assert_eq!(
            got,
            Some(("W1AW".into(), "MEET AT THE CLUB 1900 DE K1ABC".into()))
        );
        let sh = e[2].shared();
        assert_eq!(sh.lock().unwrap().inbox.unread("KQ4TGD"), 1);
        wait_for(&e[1].shared(), 300, |_| {
            e[1].shared()
                .lock()
                .unwrap()
                .inbox
                .waiting_for("KQ4TGD")
                .is_empty()
        });
    }

    #[test]
    fn ft8_sequence() {
        let r = |t: &str, snr| ft8_reply(t, "KQ4TGD", "FM16", snr).map(|x| x.1);
        assert_eq!(r("CQ K1ABC FN42", -12.0).unwrap(), "K1ABC KQ4TGD FM16");
        assert_eq!(r("CQ POTA K1ABC FN42", -12.0).unwrap(), "K1ABC KQ4TGD FM16");
        assert_eq!(r("KQ4TGD K1ABC FN42", -7.4).unwrap(), "K1ABC KQ4TGD -07");
        assert_eq!(r("KQ4TGD K1ABC -03", 4.0).unwrap(), "K1ABC KQ4TGD R+04");
        assert_eq!(r("KQ4TGD K1ABC R-11", 0.0).unwrap(), "K1ABC KQ4TGD RR73");
        assert_eq!(r("KQ4TGD K1ABC RR73", 0.0).unwrap(), "K1ABC KQ4TGD 73");
        assert_eq!(r("KQ4TGD K1ABC 73", 0.0), None);
        assert_eq!(r("W1AW K1ABC -05", 0.0).unwrap(), "K1ABC KQ4TGD FM16");
        assert_eq!(r("CQ KQ4TGD FM16", 0.0), None);
        // a 6-character grid setting is cut to what FT8 can carry
        let six = ft8_reply("CQ K1ABC FN42", "KQ4TGD", "fm16dv", 0.0);
        assert_eq!(six.unwrap().1, "K1ABC KQ4TGD FM16");
        for t in [
            "K1ABC KQ4TGD FM16",
            "K1ABC KQ4TGD -07",
            "K1ABC KQ4TGD R+04",
            "K1ABC KQ4TGD RR73",
        ] {
            ft8::pack(t, &mut ft8::CallHash::new()).unwrap();
        }
        assert_eq!(js8_sender("K1ABC: KQ4TGD SNR?").unwrap(), "K1ABC");
        let g = vec!["@NORFOLK".to_string()];
        let r = |t: &str| js8_reply(t, "KQ4TGD", &g, -7.2);
        assert_eq!(r("K1ABC: KQ4TGD SNR?").unwrap(), "K1ABC SNR -07");
        assert_eq!(r("K1ABC: @NORFOLK SNR?").unwrap(), "K1ABC SNR -07");
        assert_eq!(r("K1ABC: @ALLCALL SNR?").unwrap(), "K1ABC SNR -07");
        assert_eq!(r("K1ABC: W1AW SNR?").unwrap(), "K1ABC ");
        assert_eq!(r("K1ABC: @HB HEARTBEAT FN42").unwrap(), "K1ABC ");
        assert_eq!(r("KQ4TGD: W1AW SNR?"), None);
        assert_eq!(js8_addressee("K1ABC: @NORFOLK HELLO").unwrap(), "@NORFOLK");
        for t in JS8_GROUPS {
            assert_eq!(
                js8::message::build("KQ4TGD", "FM16", &format!("{t} SNR?"))
                    .unwrap()
                    .len(),
                1,
                "{t}"
            );
        }
        assert!(!is_call("RR73") && !is_call("FN42") && is_call("VE3/W1AW"));
    }

    #[test]
    fn bad_message_is_reported_not_sent() {
        let s = settings(Mode::Js8, "", true);
        assert!(frames(&s, "HELLO", &mut ft8::CallHash::new()).is_err());
    }
}
