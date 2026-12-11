// SPDX-License-Identifier: GPL-3.0-or-later
//! `dispatch-sim`: run Dispatch stations against each other on a simulated HF channel, and
//! encode or decode other modes (RTTY, FT8, JS8) in WAV files.

use dispatch_app::cli::{run_sim, Opts, USAGE_SIM};
use dispatch_app::modes;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let o = match Opts::parse(&args, &[]) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    let r = match o.cmd.as_str() {
        "sim" if !o.flag("help") => run_sim(&o),
        "modes" if !o.flag("help") => modes::run(&o, &o.pos),
        _ => {
            eprintln!(
                "usage: dispatch-sim COMMAND\n  {USAGE_SIM}\n  {}",
                modes::USAGE
            );
            std::process::exit(if o.flag("help") { 0 } else { 2 });
        }
    };
    if let Err(e) = r {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
