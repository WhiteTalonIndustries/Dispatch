// SPDX-License-Identifier: GPL-3.0-or-later
//! `dispatch-station`: the Dispatch station on a real radio: Digirig Mobile (PTT on serial RTS),
//! Digirig Lite (PTT on CM108 GPIO3) or any 48 kHz sound card with VOX.
//!
//! Copyright (C) 2026 Robert Larson (KQ4TGD). This program is free software under the GNU General
//! Public License, version 3 or later; see LICENSE.

use dispatch_app::cli::{run_sim, run_station, Opts, USAGE_SIM, USAGE_STATION};
use dispatch_app::ptt::{self, Line, Ptt};
use dispatch_app::{cat, modes};
use dispatch_radio::hw;
use hw::HwAir;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const USAGE_HW: &str = "\
  bands
        List the band presets (dial frequencies, USB/DIG).
  cat-test [--ptt PORT]
        Send the CAT read command at every rate and stop-bit setting and show the replies.
  radios [ID]
        List the supported radios, or show how to connect and set up one.
  tune ft8|ft4|js8|rtty|cw|dispatch|swl BAND [--freq HZ] [--demod am|usb|lsb] [--radio ID]
       [--ptt PORT] [--cat-baud N]   (bands: see `bands`)
        Set the radio to a preset, or to --freq, in its data mode, and read the frequency back.
        --radio picks the CAT protocol and rate (default: Yaesu FT-857/897 at 4800); the rate
        must match the radio's CAT rate setting.
  record [--count N] [--seconds S] [--now] [--input NAME] DIR
        Save N recordings (default 8) of S seconds (default 15, at most 300) as 12 kHz WAVs
        named by UTC time (DIR/HHMMSS.wav), each starting on a UTC multiple of S: for FT8/JS8
        one file per 15 s slot, which `modes decode` reads directly. --now starts at the next
        whole second instead.
  monitor ft8|js8|rtty [--band 40m|20m] [--input NAME] [--freq HZ | --lsb]
        Decode another mode live (receive only): FT8/JS8 every 15 s UTC slot, RTTY in 10 s
        blocks (centre found automatically unless --freq or --lsb).
  devices
        List audio devices (and whether they run at 48 kHz) and serial ports.
  levels [--input NAME] [--seconds N]
        Show the receive level once a second (aim for about -30 dBFS of band noise).
  tone [--rig R] [--tx-dbfs DB] [--freq HZ] [--seconds N]
        Key the transmitter with a steady tone, to set drive (no ALC action).

Radio options for listen, send and tone:
  --rig digirig-mobile | digirig-lite | cat | vox
        Interface profile. Mobile: PTT on RTS of its serial port. Lite: PTT on the CM108's
        GPIO3 (USB HID). cat: PTT by CAT command (needs --radio). vox: no PTT. Default: Mobile
        if a USB serial port is present, else Lite if a C-Media HID device is present, else vox.
  --radio ID            the radio (dispatch-station radios): CAT protocol and rate
  --ptt PORT            serial port for the Mobile (default: the one USB serial port found)
  --ptt-line rts|dtr    serial control line (Digirig Mobile: rts, the default)
  --input NAME / --output NAME   part of the audio device name (default: first USB device)
  --tx-dbfs DB          transmit audio peak level, dBFS (default -10)

Stations MUST keep UTC within 0.5 s (spec 8.1): enable automatic time in System Settings.";

const SILENCE_HELP: &str = "\
  A sound card always shows some noise, even with the radio off (the Digirig's own floor is
  about -88 dBFS). Exact zeros mean macOS is withholding the microphone from this program:
  - run it in the Terminal app, not over SSH;
  - or allow your terminal app (iTerm, VS Code, Warp, ...) in System Settings >
    Privacy & Security > Microphone, then quit and reopen it.";

fn usage() -> String {
    // a string continuation ("\" at a line end) drops the first line's indent: restore it
    format!(
        "usage: dispatch-station COMMAND [options]\n\n  {USAGE_STATION}\n  {USAGE_SIM}\n  {}\n  {USAGE_HW}",
        modes::USAGE
    )
}

fn open_ptt(o: &Opts) -> Result<Arc<Mutex<Ptt>>, String> {
    let line = match o.get("ptt-line").unwrap_or("rts") {
        "rts" => Line::Rts,
        "dtr" => Line::Dtr,
        l => return Err(format!("--ptt-line must be rts or dtr, not {l}")),
    };
    let cat = radio_cat(o)?;
    dispatch_radio::open_ptt(o.get("rig"), o.get("ptt"), line, cat)
}

/// CAT protocol and rate from --radio (and --cat-baud, --cat-proto).
fn radio_cat(o: &Opts) -> Result<Option<(cat::Proto, u32)>, String> {
    let radio = match o.get("radio") {
        Some(id) => Some(
            dispatch_app::radios::find(id)
                .ok_or(format!("unknown radio {id} (see: dispatch-station radios)"))?,
        ),
        None => None,
    };
    let proto = match o.get("cat-proto") {
        Some(p) => Some(cat::Proto::parse(p).ok_or(format!("unknown CAT protocol {p}"))?),
        None => radio.and_then(|r| r.proto),
    };
    let baud = match o.get("cat-baud") {
        Some(_) => o.num("cat-baud", 4800.0)? as u32,
        None => radio.map(|r| r.baud).unwrap_or(4800),
    };
    Ok(proto.map(|p| (p, baud)))
}

fn open_air(o: &Opts) -> Result<HwAir, String> {
    let ptt = open_ptt(o)?;
    HwAir::open(
        o.get("input"),
        o.get("output"),
        ptt,
        o.num("tx-dbfs", -10.0)?,
    )
}

fn devices() -> Result<(), String> {
    use cpal::traits::{DeviceTrait, HostTrait};
    let host = cpal::default_host();
    for (input, what) in [(true, "input"), (false, "output")] {
        println!("audio {what} devices:");
        let devs: Vec<cpal::Device> = if input {
            host.input_devices().map_err(|e| e.to_string())?.collect()
        } else {
            host.output_devices().map_err(|e| e.to_string())?.collect()
        };
        for d in devs {
            let ok = if hw::supports_48k(&d, input) {
                "48 kHz ok"
            } else {
                "no 48 kHz"
            };
            println!("  {}  ({ok})", d.name().unwrap_or_else(|_| "?".into()));
        }
    }
    println!("Serial ports (Digirig Mobile PTT, CAT):");
    for p in ptt::serial::candidates() {
        println!("  {p}");
    }
    match ptt::cm108::Device::open() {
        Ok(d) => println!("CM108 HID (Digirig Lite PTT): {}", d.describe()),
        Err(e) => println!("CM108 HID (Digirig Lite PTT): {e}"),
    }
    println!("detected rig: {}", Ptt::detect().name());
    Ok(())
}

fn dbfs(p: f64) -> f64 {
    10.0 * p.max(1e-20).log10()
}

fn levels(o: &Opts) -> Result<(), String> {
    let air = HwAir::open(
        o.get("input"),
        o.get("output"),
        Arc::new(Mutex::new(Ptt::None)),
        -10.0,
    )?;
    let secs = o.num("seconds", 10.0)? as u32;
    println!("receive level, 1 s blocks (full scale = 0 dBFS):");
    for _ in 0..secs {
        std::thread::sleep(Duration::from_secs(1));
        let x = air.recent_48k(1.0);
        let p = x.iter().map(|&v| (v as f64) * (v as f64)).sum::<f64>() / x.len().max(1) as f64;
        let pk = x.iter().fold(0.0f32, |m, &v| m.max(v.abs())) as f64;
        if pk == 0.0 && o.get("input").is_some_and(hw::is_loopback) {
            println!(
                "  silence: nothing is playing into this loopback device (set the Sound output \
                 to it, or to a Multi-Output Device that includes it, then restart the audio)"
            );
            continue;
        }
        if pk == 0.0 {
            println!("  digital silence: every sample is exactly 0");
            println!("{SILENCE_HELP}");
            return Err("no audio from the input device".into());
        }
        let note = if pk >= 0.99 {
            "  CLIPPING: turn the receive level down"
        } else if dbfs(p) < -70.0 {
            "  very low: turn the receive level up"
        } else {
            ""
        };
        println!(
            "  rms {:6.1} dBFS  peak {:6.1} dBFS{note}",
            dbfs(p),
            2.0 * dbfs(pk)
        );
    }
    Ok(())
}

fn tone(o: &Opts) -> Result<(), String> {
    use dispatch_app::air::Air;
    let mut air = open_air(o)?;
    let f = o.num("freq", 1250.0)?;
    let secs = o.num("seconds", 5.0)?.clamp(0.5, 30.0);
    let n = (secs * 12_000.0) as usize;
    let x: Vec<f64> = (0..n)
        .map(|i| (2.0 * std::f64::consts::PI * f * i as f64 / 12_000.0).sin())
        .collect();
    println!(
        "transmitting {f:.0} Hz for {secs:.1} s at {:.1} dBFS",
        o.num("tx-dbfs", -10.0)?
    );
    let t = air.now() + 0.5;
    air.transmit(t, &x);
    println!("done");
    Ok(())
}

/// Tune the radio by CAT to a preset (or --freq) in DIG mode.
fn tune(o: &Opts, mode: &str, band: Option<&str>) -> Result<(), String> {
    let hz = match o.get("freq") {
        Some(_) if band.is_none() => o.num("freq", 0.0)? as u64,
        _ => {
            let b = band.ok_or("give a band: 40m or 20m (or --freq HZ)")?;
            cat::preset(mode, b).ok_or(format!(
                "no preset for {mode} on {b} (see: dispatch-station bands)"
            ))?
        }
    };
    let port = match o.get("ptt") {
        Some(p) => p.to_string(),
        None => ptt::serial::guess_port()?,
    };
    let (proto, baud) = radio_cat(o)?.unwrap_or((cat::Proto::Yaesu5, 4800));
    let mut c = cat::Cat::open(&port, proto, baud)?;
    // listening presets put the radio in AM; everything else in its data mode
    let rm = match o.get("demod").map(str::to_ascii_uppercase).as_deref() {
        Some("USB") => cat::RigMode::Usb,
        Some("LSB") => cat::RigMode::Lsb,
        Some("AM") => cat::RigMode::Am,
        _ if mode == "swl" => cat::RigMode::Am,
        _ => cat::RigMode::Data,
    };
    let got = c.tune_in(hz, rm)?;
    println!(
        "radio on {:.4} MHz, {} (asked {:.4} MHz) via {port}, {} at {baud} baud",
        got as f64 / 1e6,
        rm.name(),
        hz as f64 / 1e6,
        proto.key()
    );
    if got != hz {
        return Err("the radio reports a different frequency".into());
    }
    Ok(())
}

fn record(o: &Opts) -> Result<(), String> {
    use dispatch_app::air::{hms, Air};
    let dir = o.pos.first().ok_or("give a folder to record into")?.clone();
    std::fs::create_dir_all(&dir).map_err(|e| format!("{dir}: {e}"))?;
    let n = o.num("count", 8.0)? as usize;
    let secs = o.num("seconds", 15.0)?.clamp(1.0, 300.0);
    let mut air = HwAir::open(
        o.get("input"),
        o.get("output"),
        Arc::new(Mutex::new(Ptt::None)),
        -10.0,
    )?;
    let mut t = if o.flag("now") {
        air.now().ceil()
    } else {
        (air.now() / secs).ceil() * secs
    };
    for i in 0..n {
        let wait = t - air.now();
        println!(
            "recording {}/{n}: {} to {} UTC{}",
            i + 1,
            hms(t),
            hms(t + secs),
            if wait > 1.0 {
                format!(" (starts in {wait:.0} s)")
            } else {
                String::new()
            }
        );
        let x = air.capture(t, t + secs);
        let path = format!("{dir}/{}.wav", hms(t).replace(':', ""));
        modes::write_wav(&path, &x)?;
        let pk = x.iter().fold(0.0f64, |m, v| m.max(v.abs()));
        println!("{path}  peak {:.1} dBFS", 20.0 * pk.max(1e-10).log10());
        t += secs;
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if matches!(
        args.first().map(|s| s.as_str()),
        Some("--version" | "-V" | "version")
    ) {
        println!("dispatch-station {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    let o = match Opts::parse(&args, &["now"]) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e}\n\n{}", usage());
            std::process::exit(2);
        }
    };
    let r = match o.cmd.as_str() {
        "" | "help" => {
            println!("{}", usage());
            Ok(())
        }
        _ if o.flag("help") => {
            println!("{}", usage());
            Ok(())
        }
        "devices" => devices(),
        "levels" => levels(&o),
        "tone" => tone(&o),
        "sim" => run_sim(&o),
        "modes" => modes::run(&o, &o.pos),
        "record" => record(&o),
        "radios" => (|| {
            match o.pos.first() {
                Some(id) => {
                    let r = dispatch_app::radios::find(id).ok_or(format!("unknown radio {id}"))?;
                    println!("{}\n", r.name);
                    for l in r.instructions() {
                        println!("  {l}");
                    }
                    println!("\n  Use: --radio {} --rig {}", r.id, r.rig(false));
                }
                None => {
                    for r in dispatch_app::radios::RADIOS {
                        println!("{:<11} {}", r.id, r.name);
                    }
                    println!("\ndispatch-station radios ID   shows how to set one up");
                }
            }
            Ok(())
        })(),
        "bands" => {
            println!("mode      band    dial (DIG USER-U; swl in AM)");
            for (m, b, f, note) in cat::PRESETS {
                println!("{m:<9} {b:<7} {:>10.4} MHz  {note}", *f as f64 / 1e6);
            }
            Ok(())
        }
        "cat-test" => (|| {
            let port = match o.get("ptt") {
                Some(p) => p.to_string(),
                None => ptt::serial::guess_port()?,
            };
            println!("CAT probe on {port} (close other programs using it first)");
            for l in cat::probe(&port) {
                println!("  {l}");
            }
            Ok(())
        })(),
        "tune" => tune(
            &o,
            o.pos.first().map(|s| s.as_str()).unwrap_or(""),
            o.pos.get(1).map(|s| s.as_str()),
        ),
        "monitor" => {
            let mode = o.pos.first().cloned().unwrap_or_default();
            if let Some(b) = o.get("band") {
                if let Err(e) = tune(&o, &mode, Some(b)) {
                    eprintln!("error: {e}");
                    std::process::exit(1);
                }
            }
            let stop = AtomicBool::new(false);
            HwAir::open(
                o.get("input"),
                o.get("output"),
                Arc::new(Mutex::new(Ptt::None)),
                -10.0,
            )
            .and_then(|mut air| modes::monitor(&mut air, &mode, &o, &stop))
        }
        "listen" | "send" | "bulletin" => {
            let stop = AtomicBool::new(false);
            open_air(&o).and_then(|air| run_station(&o, Box::new(air), &stop))
        }
        c => Err(format!("unknown command {c}\n\n{}", usage())),
    };
    if let Err(e) = r {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
