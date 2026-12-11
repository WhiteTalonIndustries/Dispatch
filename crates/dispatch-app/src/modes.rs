// SPDX-License-Identifier: GPL-3.0-or-later
//! Other modes from the command line: encode to WAV, decode WAV, and decode live audio.

use crate::air::{hms, Air};
use crate::cli::Opts;
use dispatch_core::frame::parse_payload;
use dispatch_core::resample::decimate4;
use dispatch_core::rx::Receiver;
use dispatch_core::textcodec::{decode_bits, Model};
use dispatch_core::FS;
use dispatch_modes::{ft8, js8, rtty};
use std::sync::atomic::{AtomicBool, Ordering};

pub const USAGE: &str = "\
  modes encode ft8|js8|rtty --text TEXT [--freq HZ] [--call ID --grid GRID] OUT.wav
        Write a 12 kHz WAV of a transmission (FT8/JS8: tone 0 at --freq, default 1500 Hz,
        starting 0.5 s into a 15 s slot; JS8 needs --call; RTTY: centred on --freq, USB
        sense, or --lsb for 2125/2295 Hz).
  modes decode ft8|js8|rtty|dispatch FILE.wav... [--shift HZ]
        Decode recordings (16-bit WAV at any sample rate). FT8/JS8: each file is one 15 s slot.
        dispatch: scans a recording of any length (a WebSDR or KiwiSDR recording, say) for
        Dispatch frames. --shift moves the audio up (+) or down (-) first, to correct an SDR
        tuned off your dial frequency (the receiver itself allows about +-6 Hz).";

pub fn read_wav(path: &str) -> Result<Vec<f64>, String> {
    let b = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    if b.len() < 44 || &b[0..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return Err(format!("{path}: not a WAV file"));
    }
    let (mut i, mut ch, mut rate, mut bits) = (12usize, 1usize, 0u32, 0u16);
    while i + 8 <= b.len() {
        let id = &b[i..i + 4];
        let n = u32::from_le_bytes(b[i + 4..i + 8].try_into().unwrap()) as usize;
        if id == b"fmt " {
            ch = u16::from_le_bytes([b[i + 10], b[i + 11]]) as usize;
            rate = u32::from_le_bytes(b[i + 12..i + 16].try_into().unwrap());
            bits = u16::from_le_bytes([b[i + 22], b[i + 23]]);
        } else if id == b"data" {
            if bits != 16 {
                return Err(format!("{path}: only 16-bit PCM is supported"));
            }
            let d = &b[i + 8..(i + 8 + n).min(b.len())];
            let x: Vec<f64> = d
                .chunks(2 * ch)
                .filter(|c| c.len() >= 2)
                .map(|c| i16::from_le_bytes([c[0], c[1]]) as f64 / 32768.0)
                .collect();
            return Ok(match rate {
                12_000 => x,
                48_000 => decimate4(&x),
                r => resample(&x, r as f64),
            });
        }
        i += 8 + n + (n & 1);
    }
    Err(format!("{path}: no audio data"))
}

/// Any sample rate -> 12 kHz: windowed-sinc interpolation, low-pass at 0.45 of the lower rate.
pub fn resample(x: &[f64], rate: f64) -> Vec<f64> {
    let fs = FS as f64;
    let ratio = rate / fs; // input samples per output sample
    let fc = 0.45 * fs.min(rate) / rate; // cut-off, cycles per input sample
    let half = (16.0 * ratio.max(1.0)).ceil() as isize;
    let n = (x.len() as f64 / ratio) as usize;
    (0..n)
        .map(|k| {
            let u = k as f64 * ratio;
            let c = u.floor() as isize;
            let (mut acc, mut wsum) = (0.0, 0.0);
            for i in c - half + 1..=c + half {
                if i < 0 || i as usize >= x.len() {
                    continue;
                }
                let d = u - i as f64;
                let s = if d.abs() < 1e-12 {
                    2.0 * fc
                } else {
                    (2.0 * std::f64::consts::PI * fc * d).sin() / (std::f64::consts::PI * d)
                };
                let w = 0.5 + 0.5 * (std::f64::consts::PI * d / half as f64).cos();
                acc += x[i as usize] * s * w;
                wsum += s * w;
            }
            if wsum.abs() > 1e-12 {
                acc / wsum
            } else {
                0.0
            }
        })
        .collect()
}

/// Shift audio up by `hz` (single sideband shift through the analytic signal).
pub fn shift(x: &[f64], hz: f64) -> Vec<f64> {
    let z = dispatch_core::channel::analytic(x);
    let w = 2.0 * std::f64::consts::PI * hz / FS as f64;
    z.iter()
        .enumerate()
        .map(|(i, v)| (*v * dispatch_core::fft::C::cis(w * i as f64)).re)
        .collect()
}

/// A Dispatch frame found in a recording.
pub struct Found {
    pub t_s: f64,
    pub snr_db: f64,
    pub freq_offset: f64,
    pub line: String,
}

/// Scan a recording of any length for Dispatch DATA frames: 30 s windows every 1.75 s (the
/// receiver searches 2 s of start times in each window).
pub fn scan_dispatch(x: &[f64]) -> Vec<Found> {
    let rx = Receiver::new();
    let m = Model::v1();
    let win = (30.5 * FS as f64) as usize;
    let step = (1.75 * FS as f64) as usize;
    let mut seen: Vec<(Vec<u8>, usize)> = Vec::new();
    let mut out = Vec::new();
    let mut s0 = 0usize;
    loop {
        let end = (s0 + win).min(x.len());
        if end <= s0 || end - s0 < dispatch_core::FRAME_SAMPLES {
            break;
        }
        for d in rx.receive(&x[s0..end]) {
            let at = s0 + d.start;
            // the same frame seen from overlapping windows; repeats of a bulletin are kept
            if seen
                .iter()
                .any(|(p, a)| *p == d.payload && (*a as isize - at as isize).abs() < FS as isize)
            {
                continue;
            }
            seen.push((d.payload.clone(), at));
            let line = match parse_payload(&d.payload) {
                Some(p) => format!(
                    "{} > {} part {}{} link {}{}: {}",
                    p.sender,
                    p.dest.as_deref().unwrap_or("all"),
                    p.header.part,
                    if p.header.more == 1 { "+" } else { "" },
                    p.header.link,
                    if p.header.profile == 1 {
                        " (business)"
                    } else {
                        ""
                    },
                    decode_bits(&p.body, &m, false)
                ),
                None => "(frame passed CRC but did not parse)".into(),
            };
            out.push(Found {
                t_s: at as f64 / FS as f64,
                snr_db: d.snr_db,
                freq_offset: d.freq_offset,
                line,
            });
        }
        if end == x.len() {
            break;
        }
        s0 += step;
    }
    out.sort_by(|a, b| a.t_s.partial_cmp(&b.t_s).unwrap());
    out
}

pub fn write_wav(path: &str, x: &[f64]) -> Result<(), String> {
    let n = x.len() * 2;
    let mut b = Vec::with_capacity(44 + n);
    b.extend(b"RIFF");
    b.extend(((36 + n) as u32).to_le_bytes());
    b.extend(b"WAVEfmt ");
    b.extend(16u32.to_le_bytes());
    b.extend(1u16.to_le_bytes());
    b.extend(1u16.to_le_bytes());
    b.extend((FS as u32).to_le_bytes());
    b.extend((FS as u32 * 2).to_le_bytes());
    b.extend(2u16.to_le_bytes());
    b.extend(16u16.to_le_bytes());
    b.extend(b"data");
    b.extend((n as u32).to_le_bytes());
    for v in x {
        b.extend(((v * 16384.0).round().clamp(-32768.0, 32767.0) as i16).to_le_bytes());
    }
    std::fs::write(path, b).map_err(|e| format!("{path}: {e}"))
}

fn ft8_line(d: &ft8::Decode) -> String {
    format!(
        "{:+4.0} dB {:+5.1} s {:5.0} Hz  FT8  {}",
        d.snr_db, d.dt_s, d.freq_hz, d.text
    )
}

fn js8_line(d: &js8::Decode) -> String {
    format!(
        "{:+4.0} dB {:+5.1} s {:5.0} Hz  JS8  {}  [{} {}]",
        d.snr_db, d.dt_s, d.freq_hz, d.text, d.frame, d.itype
    )
}

/// `modes encode|decode ...` (args after "modes").
pub fn run(o: &Opts, files: &[String]) -> Result<(), String> {
    let sub = files.first().map(|s| s.as_str()).unwrap_or("");
    let mode = files
        .get(1)
        .map(|s| s.as_str())
        .ok_or(format!("usage:\n{USAGE}"))?;
    let rest = &files[2..];
    match sub {
        "encode" => {
            let out = rest.first().ok_or("give an output file")?;
            let text = o.need("text")?;
            let f = o.num("freq", 1500.0)?;
            let x = match mode {
                "ft8" => {
                    let mut x = vec![0.0; 15 * FS];
                    let a = ft8::encode(text, f, &mut ft8::CallHash::new())?;
                    x[FS / 2..FS / 2 + a.len()].copy_from_slice(&a);
                    x
                }
                "js8" => js8::encode(o.need("call")?, o.get("grid").unwrap_or(""), text, f)?,
                "rtty" => {
                    let p = if o.flag("lsb") {
                        rtty::Params::lsb_afsk()
                    } else {
                        rtty::Params::usb(f)
                    };
                    rtty::modulate(text, &p, 0.5)
                }
                m => return Err(format!("unknown mode {m}")),
            };
            write_wav(out, &x)?;
            println!("wrote {out}: {:.1} s", x.len() as f64 / FS as f64);
            Ok(())
        }
        "decode" => {
            let mut hash = ft8::CallHash::new();
            for f in rest {
                let mut x = read_wav(f)?;
                if let Some(h) = o.get("shift") {
                    let h: f64 = h
                        .parse()
                        .map_err(|_| format!("--shift: not a number: {h}"))?;
                    x = shift(&x, h);
                }
                println!("{f}:");
                match mode {
                    "ft8" => ft8::decode(&x, &mut hash)
                        .iter()
                        .for_each(|d| println!("  {}", ft8_line(d))),
                    "js8" => {
                        // a file may hold several slots (as `modes encode js8` writes)
                        for (k, s) in x.chunks(15 * FS).enumerate() {
                            for d in js8::decode(s) {
                                println!("  slot {k} {}", js8_line(&d));
                            }
                        }
                    }
                    "dispatch" => {
                        let found = scan_dispatch(&x);
                        if found.is_empty() {
                            println!("  no Dispatch frames");
                        }
                        for d in found {
                            println!(
                                "  {:7.2} s {:+4.0} dB {:+5.1} Hz  {}",
                                d.t_s, d.snr_db, d.freq_offset, d.line
                            );
                        }
                    }
                    "rtty" => {
                        let p = if o.flag("lsb") {
                            rtty::Params::lsb_afsk()
                        } else {
                            let c = match o.get("freq") {
                                Some(_) => o.num("freq", 0.0)?,
                                None => rtty::find_center(&x, 300.0, 3000.0)
                                    .ok_or("no RTTY signal found")?,
                            };
                            println!("  centre {c:.0} Hz");
                            rtty::Params::usb(c)
                        };
                        println!("  {}", rtty::demodulate(&x, &p));
                    }
                    m => return Err(format!("unknown mode {m}")),
                }
            }
            Ok(())
        }
        _ => Err(format!("usage:\n{USAGE}")),
    }
}

/// Decode a mode live from a radio until `stop` is set. FT8/JS8 decode each 15 s UTC slot;
/// RTTY decodes successive 10 s blocks (a character on a block boundary can be lost).
pub fn monitor(air: &mut dyn Air, mode: &str, o: &Opts, stop: &AtomicBool) -> Result<(), String> {
    let mut hash = ft8::CallHash::new();
    let period = if mode == "rtty" { 10.0 } else { 15.0 };
    let mut t = (air.now() / period).ceil() * period;
    println!("monitoring {mode}; Ctrl-C to stop");
    while !stop.load(Ordering::Relaxed) {
        let x = air.capture(t, t + period);
        match mode {
            "ft8" => ft8::decode(&x, &mut hash)
                .iter()
                .for_each(|d| println!("{} {}", hms(t), ft8_line(d))),
            "js8" => js8::decode(&x)
                .iter()
                .for_each(|d| println!("{} {}", hms(t), js8_line(d))),
            "rtty" => {
                let p = if o.flag("lsb") {
                    Some(rtty::Params::lsb_afsk())
                } else if o.get("freq").is_some() {
                    Some(rtty::Params::usb(o.num("freq", 0.0)?))
                } else {
                    rtty::find_center(&x, 300.0, 3000.0).map(rtty::Params::usb)
                };
                if let Some(p) = p {
                    let s = rtty::demodulate(&x, &p);
                    if !s.trim().is_empty() {
                        println!("{} RTTY {:.0} Hz: {s}", hms(t), p.center());
                    }
                }
            }
            m => return Err(format!("unknown mode {m}: ft8, js8 or rtty")),
        }
        t += period;
    }
    Ok(())
}
