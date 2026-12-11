// SPDX-License-Identifier: GPL-3.0-or-later
//! Hardware layer of the Dispatch station, shared by `dispatch-station` (command line) and
//! `dispatch-gui`: the sound card behind the `Air` trait, and PTT setup.
//!
//! Copyright (C) 2026 Robert Larson (KQ4TGD). GNU General Public License, version 3 or later.

pub mod hw;

use dispatch_app::cat::Proto;
use dispatch_app::ptt::{self, Line, Ptt, Rig};
use std::sync::{Arc, Mutex};

/// Open PTT for an interface profile (`None`: detect), on `port` (Mobile and CAT; `None`: the
/// one USB serial port), using `line`; `cat` (protocol and baud) is needed for the "cat"
/// profile. PTT is released if the program is interrupted.
pub fn open_ptt(
    rig: Option<&str>,
    port: Option<&str>,
    line: Line,
    cat: Option<(Proto, u32)>,
) -> Result<Arc<Mutex<Ptt>>, String> {
    let rig = match rig {
        Some(r) => Rig::parse(r)?,
        None => {
            let r = Ptt::detect();
            eprintln!("rig: {} (detected; set with --rig)", r.name());
            r
        }
    };
    let ptt = match (rig, cat) {
        (Rig::Cat, Some((proto, baud))) => Ptt::open_cat(port, proto, baud)?,
        _ => Ptt::open(rig, port, line)?,
    };
    let ptt = Arc::new(Mutex::new(ptt));
    ptt::release_on_interrupt(ptt.clone());
    Ok(ptt)
}

/// What opens the radio for a session: the recordings in `replay` if any, else the sound card
/// and PTT named in the session's settings (rig, ptt_port, input, output, tx_dbfs, and
/// listen_out: where to play the received audio for listening).
pub fn opener(
    cfg: &dispatch_app::session::Config,
    replay: &[String],
) -> dispatch_app::session::Opener {
    let opt = |k: &str| {
        let v = cfg.get(k, "");
        (!v.trim().is_empty()).then(|| v.trim().to_string())
    };
    let rig = cfg.get("rig", "auto");
    let (port, input, output) = (opt("ptt_port"), opt("input"), opt("output"));
    let listen = opt("listen_out");
    let dbfs: f64 = cfg.get("tx_dbfs", "-10").parse().unwrap_or(-10.0);
    let cat = dispatch_app::session::cat_settings(cfg);
    let replay = replay.to_vec();
    Box::new(move || {
        if !replay.is_empty() {
            let air = dispatch_app::replay::ReplayAir::open(&replay)?;
            return Ok(Box::new(air) as Box<dyn dispatch_app::air::Air>);
        }
        let rig = (rig != "auto").then_some(rig.as_str());
        let ptt = open_ptt(rig, port.as_deref(), Line::Rts, cat)?;
        let mut air = hw::HwAir::open(input.as_deref(), output.as_deref(), ptt, dbfs)?;
        if let Some(l) = &listen {
            air = air
                .with_monitor(l)
                .map_err(|e| format!("listening device: {e} (Radio panel: SWL audio out)"))?;
        }
        Ok(Box::new(air) as Box<dyn dispatch_app::air::Air>)
    })
}

/// Turn listening on or off for the session's mode: SWL always (with a listening device set),
/// the other modes when "listen_all" is on; at "listen_db".
pub fn update_monitor(s: &dispatch_app::session::Session) {
    let on = !s.cfg.get("listen_out", "").trim().is_empty()
        && (s.mode() == dispatch_app::op::Mode::Swl || s.cfg.get("listen_all", "0") == "1");
    let db: f64 = s.cfg.get("listen_db", "10").parse().unwrap_or(10.0);
    hw::MONITOR.set(on, db);
}
