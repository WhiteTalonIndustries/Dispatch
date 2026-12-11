// SPDX-License-Identifier: GPL-3.0-or-later
//! # dispatch-modes
//!
//! Other HF modes for the Dispatch station (spec 1.7, 9.2): RTTY, CW, FT8, FT4 and JS8, to monitor
//! and work them from the same application and to recognise them as interference. No
//! dependencies beyond `dispatch-core`; audio is `f64` at 12 kHz.
//!
//! Copyright (C) 2026 Robert Larson (KQ4TGD). GNU General Public License, version 3 or later.

// Index loops mirror the reference implementations line for line.
#![allow(clippy::needless_range_loop)]

pub mod cw;
pub mod ft4;
pub mod ft8;
pub mod js8;
pub mod rtty;
