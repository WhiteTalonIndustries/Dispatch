// SPDX-License-Identifier: GPL-3.0-or-later
//! Recordings played back as a radio, in real time: for trying the GUI and the decoders without
//! a radio. Each file is one 15 s slot (as `dispatch-station record` saves them); playback starts
//! at the next 15 s UTC boundary and loops. Transmissions are timed but go nowhere.

use crate::air::Air;
use dispatch_core::FS;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn utc() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn sleep_until(t: f64) {
    let d = t - utc();
    if d > 0.0 {
        std::thread::sleep(Duration::from_secs_f64(d));
    }
}

pub struct ReplayAir {
    audio: Vec<f64>, // all files, each padded or cut to 15 s
    start: f64,
}

impl ReplayAir {
    /// WAV files, or folders of them (sorted by name).
    pub fn open(paths: &[String]) -> Result<ReplayAir, String> {
        let mut files = Vec::new();
        for p in paths {
            let path = std::path::Path::new(p);
            if path.is_dir() {
                let mut v: Vec<String> = std::fs::read_dir(path)
                    .map_err(|e| format!("{p}: {e}"))?
                    .filter_map(|e| e.ok())
                    .map(|e| e.path().to_string_lossy().into_owned())
                    .filter(|f| f.to_ascii_lowercase().ends_with(".wav"))
                    .collect();
                v.sort();
                files.extend(v);
            } else {
                files.push(p.clone());
            }
        }
        if files.is_empty() {
            return Err("no WAV files to replay".into());
        }
        let slot = 15 * FS;
        let mut audio = Vec::with_capacity(files.len() * slot);
        for f in &files {
            let mut x = crate::modes::read_wav(f)?;
            x.resize(slot, 0.0);
            audio.extend(x);
        }
        let start = (utc() / 15.0).ceil() * 15.0;
        Ok(ReplayAir { audio, start })
    }
}

impl Air for ReplayAir {
    fn now(&self) -> f64 {
        utc()
    }

    fn capture(&mut self, t0: f64, t1: f64) -> Vec<f64> {
        sleep_until(t1);
        let n = ((t1 - t0) * FS as f64).round().max(0.0) as usize;
        let i0 = ((t0 - self.start) * FS as f64).round() as i64;
        let len = self.audio.len() as i64;
        (0..n as i64)
            .map(|k| {
                let i = i0 + k;
                if i < 0 {
                    0.0
                } else {
                    self.audio[(i % len) as usize]
                }
            })
            .collect()
    }

    fn transmit(&mut self, t0: f64, x: &[f64]) {
        sleep_until(t0.max(utc()) + x.len() as f64 / FS as f64);
    }

    fn idle_until(&mut self, t: f64) {
        sleep_until(t);
    }
}
