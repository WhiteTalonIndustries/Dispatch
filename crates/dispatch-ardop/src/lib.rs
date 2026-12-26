// SPDX-License-Identifier: GPL-3.0-or-later
//! # dispatch-ardop
//!
//! ARDOP 1, the open amateur protocol for error-free links over HF, as used by Winlink. The
//! modem and link are ardopb's core in C (`csrc`, MIT licence), which comes from ardopcf; this is
//! a safe wrapper around one station.
//!
//! No device and no clock: give a `Station` the received audio (12 kHz) with `rx`, call `timer`
//! often, and send whatever `take_tx` returns. Times are samples counted since any fixed start.
//! While a frame is being sent nothing is received; call `tx_done` when it has gone out.
//!
//! Copyright (C) 2026 Robert Larson (KQ4TGD). GNU General Public License, version 3 or later.

use std::ffi::{c_char, c_int, CStr, CString};

/// Sample rate of all audio, Hz.
pub const FS: u64 = 12_000;
/// Bytes that can wait to be sent.
pub const TX_ROOM: usize = 65_536;

#[repr(C)]
struct RawEvent {
    kind: i32,
    frame_type: i32,
    quality: i32,
    sn: i32,
    offset_hz: f32,
    len: u32,
    data: [u8; 1024],
}

#[repr(C)]
struct Raw {
    _private: [u8; 0],
}

extern "C" {
    fn da_new(call: *const c_char, grid: *const c_char) -> *mut Raw;
    fn da_free(s: *mut Raw);
    fn da_config(s: *mut Raw, bw: c_int, listen: bool, idle_timeout_s: c_int);
    fn da_rx(s: *mut Raw, x: *const i16, n: usize, now: u64);
    fn da_timer(s: *mut Raw, now: u64);
    fn da_command(
        s: *mut Raw,
        kind: c_int,
        target: *const c_char,
        data: *const u8,
        len: usize,
        arg: c_int,
        now: u64,
    ) -> bool;
    fn da_tx(s: *mut Raw, x: *mut *const i16, frame_type: *mut c_int) -> usize;
    fn da_tx_done(s: *mut Raw, now: u64);
    fn da_next(s: *mut Raw, out: *mut RawEvent) -> bool;
    fn da_state(s: *const Raw) -> c_int;
    fn da_buffer(s: *const Raw) -> usize;
    fn da_room(s: *const Raw) -> usize;
    fn da_bandwidth(s: *const Raw) -> c_int;
    fn da_busy(s: *const Raw) -> bool;
    fn da_lost(s: *const Raw) -> u32;
    fn da_frame_name(frame_type: c_int) -> *const c_char;
    fn da_id_every(s: *mut Raw, samples: u64);
}

// ardop_host_cmd_kind
const CMD_CONNECT: c_int = 0;
const CMD_DISCONNECT: c_int = 1;
const CMD_ABORT: c_int = 2;
const CMD_SEND_DATA: c_int = 3;
const CMD_SEND_ID: c_int = 6;

/// Where the link is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Not connected.
    Idle,
    /// Calling, or answering a call.
    Connecting,
    /// Connected; `sending`: it is our turn to send.
    Connected { sending: bool },
}

/// The widest signal we ask for or accept, Hz.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bandwidth {
    Hz200 = 200,
    Hz500 = 500,
    Hz1000 = 1000,
    Hz2000 = 2000,
}

impl Bandwidth {
    pub const ALL: [Bandwidth; 4] = [Self::Hz200, Self::Hz500, Self::Hz1000, Self::Hz2000];

    pub fn from_hz(hz: u32) -> Option<Bandwidth> {
        Self::ALL.into_iter().find(|b| *b as u32 == hz)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// Connected with `call`, `hz` wide.
    Connected { call: String, hz: u32 },
    /// The contact ended (either side, or silence).
    Disconnected,
    /// Our call wasn't answered.
    NoAnswer,
    /// The other station refused: it is busy, or wants another bandwidth.
    Refused(String),
    /// Received data, in order and without errors.
    Data(Vec<u8>),
    /// The start of a signal was heard, `offset_hz` from where it should be.
    Leader { snr_db: i32, offset_hz: f64 },
    /// A frame was received (whoever it was for).
    Frame {
        name: &'static str,
        quality: i32,
        snr_db: i32,
        data: Vec<u8>,
    },
    /// A station identified itself.
    Id { call: String, grid: String },
    /// A frame was heard but not copied.
    Garbled { name: &'static str },
}

/// A frame to transmit.
pub struct Tx {
    pub name: &'static str,
    /// Audio at 12 kHz, unit amplitude, centred on 1500 Hz.
    pub audio: Vec<f64>,
}

/// One ARDOP station.
pub struct Station {
    raw: *mut Raw,
    /// Times to call before giving up.
    pub max_calls: u32,
    calls: u32,
    extra: Vec<Event>,
}

// SAFETY: the C side keeps everything in the allocation behind `raw`, with no globals or
// thread-local state, and only one `Station` owns it.
unsafe impl Send for Station {}

fn name(frame_type: c_int) -> &'static str {
    // SAFETY: returns a string literal
    unsafe { CStr::from_ptr(da_frame_name(frame_type)) }
        .to_str()
        .unwrap_or("?")
}

/// ARDOP's six-bit text: 8 characters in 6 bytes, the first in the highest bits.
fn unpack6(b: &[u8]) -> String {
    let v = b.iter().take(6).fold(0u64, |v, &x| v << 8 | x as u64);
    (0..8)
        .map(|i| ((v >> (42 - 6 * i) & 0x3f) as u8 + 32) as char)
        .collect()
}

/// "KQ4TGD  0" (call and SSID) as "KQ4TGD", or "KQ4TGD-7".
fn station_text(b: &[u8]) -> String {
    let t = unpack6(b);
    let (call, ssid) = t.split_at(7);
    let call = call.trim_end();
    match ssid.as_bytes()[0] {
        b'0' | b' ' => call.into(),
        c @ b'1'..=b'?' => format!("{call}-{}", c - b'0'),
        c => format!("{call}-{}", c as char),
    }
}

impl Station {
    /// `call` may have an SSID ("KQ4TGD-7"); `grid` may be empty.
    pub fn new(call: &str, grid: &str) -> Result<Station, String> {
        let bad = |what: &str| format!("ARDOP can't use the {what}");
        let c = CString::new(call.trim().to_ascii_uppercase()).map_err(|_| bad("callsign"))?;
        let mut grid: String = grid.trim().chars().take(8).collect();
        grid.truncate(grid.len() / 2 * 2);
        let g = CString::new(grid).map_err(|_| bad("grid"))?;
        // SAFETY: both are terminated strings that outlive the call
        let raw = unsafe { da_new(c.as_ptr(), g.as_ptr()) };
        if raw.is_null() {
            return Err(format!("ARDOP can't use the callsign {call:?} or grid"));
        }
        Ok(Station {
            raw,
            max_calls: 10,
            calls: 0,
            extra: Vec::new(),
        })
    }

    /// `listen`: answer calls. A contact with nothing to say is ended after `idle_s` seconds
    /// (0: never).
    pub fn configure(&mut self, bw: Bandwidth, listen: bool, idle_s: u32) {
        unsafe { da_config(self.raw, bw as c_int, listen, idle_s.min(3600) as c_int) }
    }

    /// Received audio, ending at `now`.
    pub fn rx(&mut self, x: &[f64], now: u64) {
        let y: Vec<i16> = x
            .iter()
            .map(|v| (v * 32767.0).clamp(-32768.0, 32767.0) as i16)
            .collect();
        // the core takes at most 0.1 s at a time
        let start = now.saturating_sub(y.len() as u64);
        let mut done = 0;
        for c in y.chunks(1200) {
            done += c.len() as u64;
            // SAFETY: the pointer and length are one slice
            unsafe { da_rx(self.raw, c.as_ptr(), c.len(), start + done) }
        }
    }

    /// Let time pass: repeats and give-ups happen here.
    pub fn timer(&mut self, now: u64) {
        unsafe { da_timer(self.raw, now) }
    }

    fn command(&mut self, kind: c_int, target: Option<&CStr>, data: &[u8], now: u64) -> bool {
        let t = target.map_or(std::ptr::null(), |t| t.as_ptr());
        // SAFETY: `t` is null or a terminated string, and the C side copies `data`
        unsafe { da_command(self.raw, kind, t, data.as_ptr(), data.len(), 0, now) }
    }

    /// Call a station.
    pub fn connect(&mut self, call: &str, now: u64) -> Result<(), String> {
        if self.state() != State::Idle {
            return Err("already connected or calling".into());
        }
        let c = CString::new(call.trim().to_ascii_uppercase()).map_err(|e| e.to_string())?;
        self.calls = 0;
        if self.command(CMD_CONNECT, Some(&c), &[], now) {
            Ok(())
        } else {
            Err(format!("{call:?} isn't a callsign ARDOP can call"))
        }
    }

    /// Queue bytes for the connected station; returns how many fitted.
    pub fn send(&mut self, data: &[u8], now: u64) -> usize {
        let n = data.len().min(unsafe { da_room(self.raw) });
        if n == 0 || !self.command(CMD_SEND_DATA, None, &data[..n], now) {
            return 0;
        }
        n
    }

    /// End the contact properly (queued data is not waited for).
    pub fn disconnect(&mut self, now: u64) {
        self.command(CMD_DISCONNECT, None, &[], now);
    }

    /// Stop at once, without telling the other station.
    pub fn abort(&mut self, now: u64) {
        self.command(CMD_ABORT, None, &[], now);
        let _ = self.take_raw_tx();
        self.tx_done(now);
        let _ = self.take_raw_tx();
    }

    /// Send our callsign and grid (only when not connected).
    pub fn identify(&mut self, now: u64) {
        self.command(CMD_SEND_ID, None, &[], now);
    }

    fn take_raw_tx(&mut self) -> Option<(&'static str, &[i16])> {
        let mut p = std::ptr::null();
        let mut t = 0;
        // SAFETY: `p` points at `n` samples inside the station, borrowed with it
        unsafe {
            let n = da_tx(self.raw, &mut p, &mut t);
            (n > 0).then(|| (name(t), std::slice::from_raw_parts(p, n)))
        }
    }

    /// The frame to transmit now, if there is one. Call `tx_done` once it has gone out.
    pub fn take_tx(&mut self, now: u64) -> Option<Tx> {
        if unsafe { da_state(self.raw) } == 1 {
            // calling: the core would go on for ever
            self.take_raw_tx()?;
            self.calls += 1;
            if self.calls > self.max_calls {
                self.abort(now);
                self.extra.push(Event::NoAnswer);
                return None;
            }
        }
        let (name, x) = self.take_raw_tx()?;
        let peak = x.iter().map(|v| v.unsigned_abs()).max().unwrap_or(0).max(1) as f64;
        Some(Tx {
            name,
            audio: x.iter().map(|&v| v as f64 / peak).collect(),
        })
    }

    /// The frame from `take_tx` has been sent, or was cut off.
    pub fn tx_done(&mut self, now: u64) {
        unsafe { da_tx_done(self.raw, now) }
    }

    pub fn state(&self) -> State {
        match unsafe { da_state(self.raw) } {
            0 | 9 => State::Idle,
            1 | 2 | 4 => State::Connecting,
            3 | 6 => State::Connected { sending: true },
            _ => State::Connected { sending: false },
        }
    }

    /// Bytes not yet received by the other station.
    pub fn pending(&self) -> usize {
        unsafe { da_buffer(self.raw) }
    }

    /// Width of the contact, Hz.
    pub fn bandwidth_hz(&self) -> u32 {
        unsafe { da_bandwidth(self.raw) }.max(0) as u32
    }

    /// Somebody is using the frequency (looked at only when not connected).
    pub fn channel_busy(&self) -> bool {
        unsafe { da_busy(self.raw) }
    }

    /// Everything that happened since the last call.
    pub fn events(&mut self) -> Vec<Event> {
        let mut out = std::mem::take(&mut self.extra);
        let mut e = RawEvent {
            kind: 0,
            frame_type: 0,
            quality: 0,
            sn: 0,
            offset_hz: 0.0,
            len: 0,
            data: [0; 1024],
        };
        while unsafe { da_next(self.raw, &mut e) } {
            let data = &e.data[..(e.len as usize).min(1024)];
            match e.kind {
                1 => out.extend(host_event(&String::from_utf8_lossy(data))),
                2 => out.push(Event::Data(data.to_vec())),
                3 => out.push(Event::Leader {
                    snr_db: e.sn,
                    offset_hz: e.offset_hz as f64,
                }),
                4 => {
                    let name = name(e.frame_type);
                    out.push(Event::Frame {
                        name,
                        quality: e.quality,
                        snr_db: e.sn,
                        data: data.to_vec(),
                    });
                    if name == "IDFrame" && data.len() >= 12 {
                        out.push(Event::Id {
                            call: station_text(data),
                            grid: unpack6(&data[6..]).trim().into(),
                        });
                    }
                }
                _ => out.push(Event::Garbled {
                    name: name(e.frame_type),
                }),
            }
        }
        out
    }

    /// Events lost because `events` wasn't called often enough.
    pub fn lost_events(&self) -> u32 {
        unsafe { da_lost(self.raw) }
    }

    #[doc(hidden)]
    pub fn identify_every(&mut self, samples: u64) {
        unsafe { da_id_every(self.raw, samples) }
    }
}

fn host_event(t: &str) -> Option<Event> {
    let mut w = t.split_whitespace();
    match w.next()? {
        "CONNECTED" => Some(Event::Connected {
            call: w.next()?.trim_end_matches("-0").into(),
            hz: w.next().and_then(|b| b.parse().ok()).unwrap_or(0),
        }),
        "DISCONNECTED" => Some(Event::Disconnected),
        "REJECTEDBUSY" => Some(Event::Refused("its frequency is busy".into())),
        "REJECTEDBW" => Some(Event::Refused("the bandwidths don't match".into())),
        _ => None,
    }
}

impl Drop for Station {
    fn drop(&mut self) {
        // SAFETY: allocated by da_new, freed once
        unsafe { da_free(self.raw) }
    }
}
