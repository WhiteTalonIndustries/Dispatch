// SPDX-License-Identifier: GPL-3.0-or-later
//! # dispatch-app
//!
//! The Dispatch station (spec 1.7): the ALE procedure run slot by slot on a radio, a simulator in
//! which several stations share one channel in virtual time, and the command line. Audio and PTT
//! hardware live in `dispatch-radio`, which implements [`air::Air`]. Other modes (RTTY, FT8, JS8)
//! come from `dispatch-modes`.
//!
//! Copyright (C) 2026 Robert Larson (KQ4TGD). Licensed under the GNU General Public License,
//! version 3 or (at your option) any later version; see LICENSE. The protocol itself
//! (`dispatch-core` and SPEC.md) is MIT.

pub mod air;
pub mod ardop;
pub mod auto;
pub mod callgrid;
pub mod cat;
pub mod cli;
pub mod cot;
pub mod geo;
pub mod illum;
pub mod inbox;
pub mod js8msg;
pub mod mercury;
pub mod modes;
pub mod op;
pub mod ptt;
pub mod radios;
pub mod rec;
pub mod replay;
pub mod report;
pub mod schedule;
pub mod session;
pub mod sim;
pub mod station;
pub mod tak;
pub mod tfr;
pub mod winlink;
