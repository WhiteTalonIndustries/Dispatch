// SPDX-License-Identifier: GPL-3.0-or-later
//! Recording the received audio to a WAV file (16-bit mono, 12 kHz), as it comes in. The
//! header is brought up to date after every piece, so the file plays even if the program stops
//! without finishing it.

use dispatch_core::FS;
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub struct Recorder {
    path: PathBuf,
    inner: Mutex<Inner>,
}

struct Inner {
    file: Option<File>,
    samples: u64,
}

impl std::fmt::Debug for Recorder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Recorder({})", self.path.display())
    }
}

fn header(samples: u64) -> [u8; 44] {
    let data = (samples * 2).min(u32::MAX as u64 - 36) as u32;
    let mut h = [0u8; 44];
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&(36 + data).to_le_bytes());
    h[8..16].copy_from_slice(b"WAVEfmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM
    h[22..24].copy_from_slice(&1u16.to_le_bytes()); // mono
    h[24..28].copy_from_slice(&(FS as u32).to_le_bytes());
    h[28..32].copy_from_slice(&(FS as u32 * 2).to_le_bytes());
    h[32..34].copy_from_slice(&2u16.to_le_bytes());
    h[34..36].copy_from_slice(&16u16.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data.to_le_bytes());
    h
}

impl Recorder {
    /// Start a new recording at `path` (its folder is made if need be).
    pub fn create(path: &Path) -> Result<Recorder, String> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        let mut f = File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
        f.write_all(&header(0)).map_err(|e| e.to_string())?;
        Ok(Recorder {
            path: path.to_path_buf(),
            inner: Mutex::new(Inner {
                file: Some(f),
                samples: 0,
            }),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Seconds recorded.
    pub fn seconds(&self) -> f64 {
        self.inner.lock().unwrap().samples as f64 / FS as f64
    }

    /// Add received audio (full scale 1.0). A write error ends the recording (the file is kept).
    pub fn write(&self, x: &[f64]) {
        let mut g = self.inner.lock().unwrap();
        if g.file.is_none() {
            return;
        }
        let mut b = Vec::with_capacity(x.len() * 2);
        for v in x {
            b.extend_from_slice(&((v.clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes());
        }
        let n = g.samples + x.len() as u64;
        let f = g.file.as_mut().unwrap();
        let ok = f.write_all(&b).is_ok()
            && f.seek(SeekFrom::Start(0)).is_ok()
            && f.write_all(&header(n)).is_ok()
            && f.seek(SeekFrom::End(0)).is_ok();
        if ok {
            g.samples = n;
        } else {
            g.file = None;
        }
    }

    /// Is it still writing (no error so far)?
    pub fn ok(&self) -> bool {
        self.inner.lock().unwrap().file.is_some()
    }
}

/// Where recordings go unless the user chose another folder.
pub fn usual_folder() -> PathBuf {
    crate::session::conf_dir().join("recordings")
}

/// The folder a setting names: empty is the usual one, and `~/` is the home folder.
pub fn folder(setting: &str) -> Result<PathBuf, String> {
    let s = setting.trim();
    if s.is_empty() {
        return Ok(usual_folder());
    }
    let home = crate::session::conf_dir().parent().map(Path::to_path_buf).unwrap_or_default();
    let p = match s.strip_prefix("~/").or_else(|| s.strip_prefix("~\\")) {
        Some(rest) => home.join(rest),
        None if s == "~" => home,
        None => PathBuf::from(s),
    };
    if !p.is_absolute() {
        return Err("give the whole path of the folder".into());
    }
    if p.exists() && !p.is_dir() {
        return Err("that is a file, not a folder".into());
    }
    Ok(p)
}

/// A file in `dir` for a recording begun at UTC `t` on `dial_hz` in `mode`, such as
/// `2026-12-11_014503Z_6070kHz_SWL-AM.wav`.
pub fn path_in(dir: &Path, t: f64, dial_hz: Option<u64>, mode: &str) -> PathBuf {
    let (d, hms) = crate::session::utc_text(t);
    let f = match dial_hz {
        Some(h) if h % 1000 == 0 => format!("_{}kHz", h / 1000),
        Some(h) => format!("_{:.1}kHz", h as f64 / 1000.0),
        None => String::new(),
    };
    dir.join(format!(
        "{d}_{}Z{f}_{mode}.wav",
        hms.replace(':', "")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_a_playable_wav() {
        let p = std::env::temp_dir().join(format!("dispatch-rec-{}.wav", std::process::id()));
        let r = Recorder::create(&p).unwrap();
        let x: Vec<f64> = (0..FS).map(|i| (i as f64 * 0.1).sin() * 0.5).collect();
        r.write(&x[..5000]);
        r.write(&x[5000..]);
        assert!((r.seconds() - 1.0).abs() < 1e-9);
        drop(r);
        let y = crate::modes::read_wav(p.to_str().unwrap()).unwrap();
        assert_eq!(y.len(), FS);
        assert!((y[100] - x[100]).abs() < 1e-3);
        let _ = std::fs::remove_file(p);
        let name = path_in(&usual_folder(), 0.0, Some(6_070_000), "SWL-AM");
        assert!(name.ends_with("recordings/1970-01-01_000000Z_6070kHz_SWL-AM.wav"));
    }

    #[test]
    fn the_folder_setting() {
        assert_eq!(folder("  ").unwrap(), usual_folder());
        let home = crate::session::conf_dir().parent().unwrap().to_path_buf();
        assert_eq!(folder("~/Music/HF radio ").unwrap(), home.join("Music/HF radio"));
        assert!(folder("Music").is_err());
        let d = std::env::temp_dir();
        assert_eq!(folder(d.to_str().unwrap()).unwrap(), d);
        let f = d.join(format!("dispatch-recfile-{}", std::process::id()));
        std::fs::write(&f, "x").unwrap();
        assert!(folder(f.to_str().unwrap()).is_err());
        let _ = std::fs::remove_file(f);
    }
}
