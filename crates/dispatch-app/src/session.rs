// SPDX-License-Identifier: GPL-3.0-or-later
//! An operating session, shared by the window (`dispatch-gui`) and the terminal version
//! (`dispatch-tui`): settings (~/.dispatch/gui.conf), the engine, the log of what was heard and
//! sent (also written to ~/.dispatch/ALL.TXT), the message being composed, and what clicking or
//! choosing a line does. The user interfaces only draw it and pass on the operator's actions.
//!
//! Copyright (C) 2026 Robert Larson (KQ4TGD). GNU General Public License, version 3 or later.

use crate::air::Air;
use crate::cat;
use crate::op::{self, Engine, Event, Heard, Mode, Settings, Shared, TxRequest};
use crate::schedule::Schedule;
use crate::tak::{Tak, TakSettings, MESH};
use crate::winlink::{telnet::SERVER, Call, Client, Via};
use dispatch_modes::js8::message::is_target;
use std::collections::BTreeMap;
use std::io::Write;
use std::sync::{Arc, Mutex};

/// UTC now, seconds since the Unix epoch.
pub fn utc() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Something for the waterfall, in order.
pub enum WfItem {
    Row(Vec<f32>),
    /// A slot boundary.
    Slot,
    /// One of our transmissions started.
    Tx,
}

/// Transmitting modes keep the dial in 1.8-54 MHz (the HF and 6 m amateur bands).
pub const TX_RANGE: std::ops::RangeInclusive<u64> = 1_800_000..=54_000_000;

/// A frequency as an operator types it: MHz ("7.0785"), kHz ("7078.5", "6070") or Hz
/// ("7078500"), optionally with its unit. Must be within 150 kHz-56 MHz (long wave to 6 m, what
/// HF radios receive).
pub fn parse_freq(s: &str) -> Result<u64, String> {
    let t = s.trim().to_ascii_lowercase();
    let (num, unit) = if let Some(n) = t.strip_suffix("mhz") {
        (n, 1e6)
    } else if let Some(n) = t.strip_suffix("khz") {
        (n, 1e3)
    } else if let Some(n) = t.strip_suffix("hz") {
        (n, 1.0)
    } else {
        (t.as_str(), 0.0)
    };
    let v: f64 = num
        .trim()
        .replace(',', "")
        .parse()
        .map_err(|_| format!("not a frequency: {s}"))?;
    let hz = if unit > 0.0 {
        v * unit
    } else if v < 100.0 {
        v * 1e6
    } else if v < 100_000.0 {
        v * 1e3
    } else {
        v
    };
    let hz = hz.round();
    // from long-wave broadcasting (153 kHz) up; "146.52" is 2 m, not 146.52 kHz
    if !(150_000.0..=56_000_000.0).contains(&hz) {
        return Err(format!("{s}: outside 0.15-56 MHz"));
    }
    Ok(hz as u64)
}

#[cfg(test)]
mod freq_tests {
    use super::parse_freq;
    #[test]
    fn frequencies_as_typed() {
        assert_eq!(parse_freq("7.078"), Ok(7_078_000));
        assert_eq!(parse_freq("7078.5"), Ok(7_078_500));
        assert_eq!(parse_freq("7078500"), Ok(7_078_500));
        assert_eq!(parse_freq(" 14.074 MHz "), Ok(14_074_000));
        assert_eq!(parse_freq("3578 kHz"), Ok(3_578_000));
        assert_eq!(parse_freq("6070"), Ok(6_070_000));
        assert_eq!(parse_freq("530"), Ok(530_000));
        assert_eq!(parse_freq("0.810"), Ok(810_000));
        assert!(parse_freq("146.52").is_err());
        assert!(parse_freq("50 kHz").is_err());
        assert!(parse_freq("abc").is_err());
    }
}

/// The CAT protocol and rate in the settings: "cat_proto" and "cat_baud", else those of the
/// chosen radio ("radio").
pub fn cat_settings(cfg: &Config) -> Option<(cat::Proto, u32)> {
    let radio = crate::radios::find(&cfg.get("radio", ""));
    let proto = cat::Proto::parse(&cfg.get("cat_proto", "")).or(radio.and_then(|r| r.proto))?;
    let baud = cfg
        .get("cat_baud", "")
        .parse()
        .ok()
        .or(radio.map(|r| r.baud))
        .unwrap_or(4800);
    Some((proto, baud))
}

/// Opens the radio on the engine thread.
pub type Opener = Box<dyn FnOnce() -> Result<Box<dyn Air>, String> + Send>;

pub const RIGS: [(&str, &str); 5] = [
    ("auto", "Detect"),
    ("digirig-mobile", "Digirig Mobile (RTS)"),
    ("digirig-lite", "Digirig Lite (CM108)"),
    ("cat", "CAT command"),
    ("vox", "VOX (no PTT)"),
];
pub const MAX_LINES: usize = 3000;
/// Saved messages until the operator edits them; {DX} becomes the station last clicked.
pub const DEFAULT_SAVED: &str = "CQ CQ CQ|HB|@ALLCALL SNR?|@ALLCALL GRID?|{DX} SNR?|{DX} HEARING?|\
                             {DX} INFO?|{DX} QUERY MSGS|{DX} 73|TNX FOR THE QSO 73";

pub fn conf_dir() -> std::path::PathBuf {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .unwrap_or_default();
    std::path::Path::new(&home).join(".dispatch")
}

/// key=value settings, kept between runs.
#[derive(Clone)]
pub struct Config(pub BTreeMap<String, String>);

impl Config {
    pub fn load() -> Config {
        let mut m = BTreeMap::new();
        if let Ok(s) = std::fs::read_to_string(conf_dir().join("gui.conf")) {
            for l in s.lines() {
                if let Some((k, v)) = l.split_once('=') {
                    m.insert(k.trim().to_string(), v.trim().to_string());
                }
            }
        }
        Config(m)
    }
    pub fn save(&self) {
        let _ = std::fs::create_dir_all(conf_dir());
        let s: String = self.0.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
        let _ = std::fs::write(conf_dir().join("gui.conf"), s);
    }
    pub fn get(&self, k: &str, default: &str) -> String {
        self.0
            .get(k)
            .cloned()
            .unwrap_or_else(|| default.to_string())
    }
    pub fn set(&mut self, k: &str, v: impl ToString) {
        self.0.insert(k.to_string(), v.to_string());
    }
}

/// UTC date and time of a Unix time: ("2026-11-25", "00:15:30").
pub fn utc_text(t: f64) -> (String, String) {
    let secs = t.max(0.0) as i64;
    let (days, s) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // civil-from-days (H. Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (
        format!("{y:04}-{m:02}-{d:02}"),
        format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60),
    )
}

pub enum Kind {
    Rx(Heard),
    Tx {
        hz: f64,
    },
    /// A multi-frame JS8 message put together.
    Js8Msg,
    /// Something the Dispatch station heard; `from` is who to answer.
    Dispatch {
        snr_db: f64,
        from: Option<String>,
    },
    Note,
    Error,
}

pub struct LogLine {
    pub t: f64,
    pub mode: Mode,
    pub kind: Kind,
    pub text: String,
    /// Addressed to us or one of our groups (or a later frame of such a JS8 message).
    pub mine: bool,
}

/// The state of an operating session.
pub struct Session {
    pub cfg: Config,
    pub engine: Option<Engine>,
    pub shared: Option<Arc<Mutex<Shared>>>,
    pub lines: Vec<LogLine>,
    pub tx_text: String,
    pub dx: String,
    pub repeat: bool,
    pub tx_even: bool,
    pub tx_hz: f64,
    pub status: String,
    pub js8_partial: Vec<(f64, String, bool)>,
    pub last_slot: i64,
    pub transmitting: bool,
    pub level_dbfs: f64,
    pub log: Option<std::fs::File>,
    /// Recordings to play instead of the radio.
    pub replay: Vec<String>,
    /// Something for us arrived since the last frame (bounce the dock icon).
    pub new_for_me: bool,
    /// RTTY text received so far.
    pub rtty_text: String,
    /// Waterfall rows and marks for the user interface to draw.
    pub wf_out: Vec<WfItem>,
    /// The recording of the received audio, if one is going (kept across Stop and Start).
    pub rec: Option<Arc<crate::rec::Recorder>>,
    /// CW: the speed being received, words per minute.
    pub cw_rx_wpm: f64,
    /// Reports heard, for the TAK map.
    pub tak: Tak,
    /// Winlink mail.
    pub mail: Client,
    /// The radio was running when a Winlink call needed it: start it again afterwards.
    mail_resume: bool,
    /// A Winlink call is done with the radio, or the SWL schedule wants it: the user interface should
    /// start it now.
    pub restart: bool,
    /// SWL recordings to make at set times.
    pub sched: Schedule,
}
impl Session {
    pub fn new(replay: Vec<String>) -> Session {
        let cfg = Config::load();
        let log = std::fs::create_dir_all(conf_dir()).ok().and_then(|_| {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(conf_dir().join("ALL.TXT"))
                .ok()
        });
        let tx_hz = cfg.get("tx_hz", "1500").parse().unwrap_or(1500.0);
        let mut s = Session {
            cfg,
            engine: None,
            shared: None,
            lines: Vec::new(),
            tx_text: String::new(),
            dx: String::new(),
            repeat: false,
            tx_even: true,
            tx_hz,
            status: "Stopped. Set your call and grid, then press Start.".into(),
            js8_partial: Vec::new(),
            last_slot: 0,
            transmitting: false,
            level_dbfs: -120.0,
            log,
            replay,
            new_for_me: false,
            rtty_text: String::new(),
            wf_out: Vec::new(),
            rec: None,
            cw_rx_wpm: 0.0,
            tak: Tak::new(Some(conf_dir().join("tak-sent.txt"))),
            mail: Client::open(&conf_dir().join("winlink")),
            mail_resume: false,
            restart: false,
            sched: Schedule::open(&conf_dir().join("swl-schedule.txt")),
        };
        s.schedule_recover();
        s
    }

    /// The Winlink connection the settings describe: by Mercury or ARDOP to `wl_them` if
    /// `wl_via` says so, else over the Internet.
    pub fn mail_call(&self) -> Call {
        let via = match self.cfg.get("wl_via", "internet").as_str() {
            "mercury" => {
                let at = self.cfg.get("merc_at", "");
                Via::Mercury {
                    at: if at.trim().is_empty() { "127.0.0.1".into() } else { at },
                    hz: self.cfg.get("merc_hz", "500").parse().unwrap_or(500),
                }
            }
            "ardop" => Via::Ardop {
                hz: self.cfg.get("ardop_hz", "500").parse().unwrap_or(500),
                polite: self.cfg.get("ardop_busy", "1") == "1",
            },
            _ => {
                let server = self.cfg.get("wl_server", "");
                Via::Internet {
                    server: if self.cfg.get("wl_test", "0") == "1" {
                        crate::winlink::telnet::TEST_SERVER.into()
                    } else if server.trim().is_empty() {
                        SERVER.into()
                    } else {
                        server
                    },
                }
            }
        };
        Call {
            direct: self.cfg.get("wl_direct", "0") == "1" && via.by_radio(),
            via,
            me: self.cfg.get("call", "").trim().to_ascii_uppercase(),
            grid: self.cfg.get("grid", "").trim().to_ascii_uppercase(),
            them: self.cfg.get("wl_them", "").trim().to_ascii_uppercase(),
            largest: self.cfg.get("wl_largest", "20000").parse().unwrap_or(20_000),
        }
    }

    /// The dial for the Winlink gateway, if one is set.
    pub fn mail_dial(&self) -> Option<u64> {
        self.cfg.get("wl_dial", "").parse().ok().filter(|&h: &u64| h > 0)
    }

    /// Connect to Winlink. By radio, the engine lets go of the radio first (which is tuned, with
    /// CAT), and is started again once the call is over. `open` makes the radio, for ARDOP.
    pub fn mail_start(&mut self, open: Opener) {
        let call = self.mail_call();
        if let Err(e) = self.mail.check(&call) {
            self.status = format!("Winlink: {e}");
            return;
        }
        let by_radio = call.via.by_radio();
        if by_radio && !self.replay.is_empty() {
            self.status = "Winlink: not by radio while recordings are being replayed".into();
            return;
        }
        if matches!(call.via, Via::Ardop { .. })
            && self.mail_dial().or(self.dial_hz()).is_some_and(|hz| !TX_RANGE.contains(&hz))
        {
            self.status = "Winlink: the dial is outside 1.8-54 MHz".into();
            return;
        }
        if by_radio && self.sched.running().is_some() {
            self.status = "Winlink: a scheduled SWL recording has the radio; end it first".into();
            return;
        }
        if by_radio && self.transmitting {
            self.status = "Winlink: wait until the transmission is over, or halt it".into();
            return;
        }
        if by_radio {
            self.mail_resume = self.engine.is_some();
            if self.mail_resume {
                self.stop();
            }
            if let Some(hz) = self.mail_dial().filter(|_| cat_settings(&self.cfg).is_some()) {
                if !TX_RANGE.contains(&hz) {
                    self.status = "Winlink: the gateway's dial is outside 1.8-54 MHz".into();
                    self.restart = std::mem::take(&mut self.mail_resume);
                    return;
                }
                if !self.cat_tune_to(hz, cat::RigMode::Data) {
                    // never call on whatever frequency the radio happens to be on
                    self.restart = std::mem::take(&mut self.mail_resume);
                    return;
                }
            }
        }
        if let Err(e) = self.mail.start(call, Some(open)) {
            self.status = format!("Winlink: {e}");
            self.restart = std::mem::take(&mut self.mail_resume);
        }
    }

    /// True (and says so) while a Winlink call has the radio.
    fn mail_has_radio(&mut self) -> bool {
        let modem = self.mail.modem();
        if let Some(m) = modem {
            self.status = format!("{m} has the radio: halt the Winlink call first");
        }
        modem.is_some()
    }

    fn mail_poll(&mut self) {
        if !self.mail.running() {
            return;
        }
        let on_radio = self.mail.on_radio();
        let news = self.mail.poll();
        for n in &news.notes {
            self.note(n);
        }
        self.new_for_me |= news.received > 0;
        self.status = self.mail.status.clone();
        if on_radio {
            self.transmitting = self.mail.ptt;
            let rows = std::mem::take(&mut self.mail.rows);
            if !rows.is_empty() {
                self.level_dbfs = self.mail.level_dbfs;
                self.wf_out.extend(rows.into_iter().map(WfItem::Row));
            }
        }
        if news.over && on_radio {
            self.transmitting = false;
            self.restart = std::mem::take(&mut self.mail_resume);
        }
    }

    pub fn mode(&self) -> Mode {
        match self.cfg.get("mode", "FT8").as_str() {
            "FT4" => Mode::Ft4,
            "JS8" => Mode::Js8,
            "RTTY" => Mode::Rtty,
            "CW" => Mode::Cw,
            "DISPATCH" => Mode::Dispatch,
            "SWL" => Mode::Swl,
            _ => Mode::Ft8,
        }
    }

    pub fn settings(&self) -> Settings {
        Settings {
            mode: self.mode(),
            mycall: self.cfg.get("call", "").to_ascii_uppercase(),
            grid: self.cfg.get("grid", "").to_ascii_uppercase(),
            tx_hz: self.tx_hz,
            tx_even: self.tx_even,
            answer: self.cfg.get("answer", "0") == "1",
            check: self.cfg.get("check", "1") == "1",
            auto_reply: self.cfg.get("auto_reply", "0") == "1",
            auto_seq: self.cfg.get("auto_seq", "0") == "1",
            hb_net: self.cfg.get("hb_net", "0") == "1",
            beacon_min: self.cfg.get("beacon_min", "0").parse().unwrap_or(0),
            forward: self.cfg.get("forward", "0") == "1",
            info: self.cfg.get("info", "").to_ascii_uppercase(),
            status: self.cfg.get("status", "").to_ascii_uppercase(),
            groups: self.groups(),
            inbox: Some(conf_dir().join("inbox.txt")),
            rtty_rev: self.cfg.get("rtty_rev", "0") == "1",
            cw_wpm: self.cw_wpm(),
            rec: self.rec.clone(),
        }
    }

    /// Is `text` addressed to our call or one of our groups (and not sent by us)?
    pub fn is_for_me(&self, text: &str) -> bool {
        let me = self.cfg.get("call", "").trim().to_ascii_uppercase();
        let groups = self.groups();
        !self.is_from_me(text)
            && text
                .split(|c: char| c.is_whitespace() || c == ':')
                .any(|w| (!me.is_empty() && w == me) || groups.iter().any(|g| g == w))
    }

    /// Sent by us ("KQ4TGD: ..." in JS8, "X KQ4TGD ..." is from us in FT8 only as the 2nd word).
    pub fn is_from_me(&self, text: &str) -> bool {
        let me = self.cfg.get("call", "").trim().to_ascii_uppercase();
        !me.is_empty()
            && (text.split(':').next().map(str::trim) == Some(me.as_str()) && text.contains(':'))
    }

    /// Groups we belong to ("@NORFOLK" ...), from the Radio panel.
    pub fn groups(&self) -> Vec<String> {
        self.cfg
            .get("groups", "")
            .split([',', ' '])
            .filter(|g| !g.trim().is_empty())
            .map(|g| {
                let g = g.trim().to_ascii_uppercase();
                if g.starts_with('@') {
                    g
                } else {
                    format!("@{g}")
                }
            })
            .collect()
    }

    /// Saved messages (the Radio panel keeps them one per line).
    pub fn saved(&self) -> Vec<String> {
        self.cfg
            .get("saved", DEFAULT_SAVED)
            .split('|')
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty())
            .collect()
    }

    /// Who the message in the TX box is addressed to: its first word if that is a callsign or
    /// group, else the last station clicked.
    pub fn addressee(&self) -> String {
        match self.tx_text.split_whitespace().next() {
            Some(w) if is_target(&w.to_ascii_uppercase()) => w.to_ascii_uppercase(),
            _ => self.dx.clone(),
        }
    }

    /// Put `to` at the front of the TX box, replacing an addressee already there.
    pub fn set_addressee(&mut self, to: &str) {
        let text = self.tx_text.trim().to_string();
        let rest = match text.split_once(' ') {
            Some((w, r)) if is_target(&w.to_ascii_uppercase()) => r,
            None if is_target(&text.to_ascii_uppercase()) => "",
            _ => text.as_str(),
        };
        self.tx_text = format!("{to} {rest}");
    }

    /// Address a station chosen on the map: ready to call it in the current mode, not sent.
    pub fn address(&mut self, call: &str) {
        self.dx = call.to_string();
        match self.mode() {
            Mode::Ft8 | Mode::Ft4 => {
                let me = self.cfg.get("call", "");
                let grid = op::grid4(&self.cfg.get("grid", ""));
                self.tx_text = format!("{call} {me} {grid}").trim().to_string();
            }
            Mode::Js8 | Mode::Dispatch => self.set_addressee(call),
            Mode::Rtty | Mode::Cw | Mode::Swl => {}
        }
        self.status = format!("{call} chosen on the map");
    }

    /// The radio's dial: a frequency the operator set (`freq`), else the mode's preset for the
    /// band.
    pub fn dial_hz(&self) -> Option<u64> {
        if let Some(hz) = self.custom_freq() {
            return Some(hz);
        }
        let mode = self.mode().name().to_ascii_lowercase();
        cat::preset(&mode, &self.band())
    }

    /// The settings key for the band: SWL keeps its own (broadcast bands), the others share one.
    fn band_key(&self) -> &'static str {
        if self.mode() == Mode::Swl {
            "swl_band"
        } else {
            "band"
        }
    }

    /// The band chosen for this mode (its first band if the one chosen has no preset here).
    pub fn band(&self) -> String {
        let mode = self.mode().name().to_ascii_lowercase();
        let bands = cat::bands(&mode);
        let b = self.cfg.get(self.band_key(), "");
        if bands.contains(&b.as_str()) || bands.is_empty() {
            return if b.is_empty() { "40m".into() } else { b };
        }
        let def = if self.mode() == Mode::Swl { "49m" } else { "40m" };
        if bands.contains(&def) { def } else { bands[0] }.to_string()
    }

    /// Choose the band (and so the preset); the caller tunes the radio after.
    pub fn set_band(&mut self, band: &str) {
        let k = self.band_key();
        self.cfg.set(k, band);
        self.cfg.save();
    }

    /// The dial frequency the operator set in place of the preset, if any.
    pub fn custom_freq(&self) -> Option<u64> {
        self.cfg.get("freq", "").trim().parse::<u64>().ok().filter(|&h| h > 0)
    }

    /// Set the dial to `hz`, or back to the preset (`None`); with CAT following mode and band,
    /// the caller tunes the radio after.
    pub fn set_freq(&mut self, hz: Option<u64>) {
        match hz {
            Some(h) if !self.mode().rx_only() && !TX_RANGE.contains(&h) => {
                self.status = format!(
                    "{:.4} MHz is outside 1.8-54 MHz: choose SWL to listen there",
                    h as f64 / 1e6
                );
                return;
            }
            Some(h) => {
                self.cfg.set("freq", h.to_string());
                self.status = format!("Dial {:.4} MHz", h as f64 / 1e6);
            }
            None => {
                self.cfg.set("freq", "");
                self.status = match self.dial_hz() {
                    Some(h) => format!("Dial back to the preset, {:.4} MHz", h as f64 / 1e6),
                    None => "Dial back to the preset".into(),
                };
            }
        }
        self.cfg.save();
    }

    /// CW sending speed, words per minute.
    pub fn cw_wpm(&self) -> f64 {
        self.cfg
            .get("cw_wpm", "20")
            .parse::<f64>()
            .unwrap_or(20.0)
            .clamp(5.0, 50.0)
    }

    /// SWL: how the radio demodulates ("AM", "USB" or "LSB").
    pub fn swl_demod(&self) -> String {
        match self.cfg.get("swl_demod", "AM").as_str() {
            d @ ("USB" | "LSB") => d.to_string(),
            _ => "AM".into(),
        }
    }

    /// The radio's mode for CAT: SWL's demodulation, else the data mode.
    pub fn cat_mode(&self) -> cat::RigMode {
        if self.mode() != Mode::Swl {
            return cat::RigMode::Data;
        }
        match self.swl_demod().as_str() {
            "USB" => cat::RigMode::Usb,
            "LSB" => cat::RigMode::Lsb,
            _ => cat::RigMode::Am,
        }
    }

    /// The folder recordings go to: the one chosen (`rec_dir`), or the usual one.
    pub fn rec_folder(&self) -> std::path::PathBuf {
        crate::rec::folder(&self.cfg.get("rec_dir", ""))
            .unwrap_or_else(|_| crate::rec::usual_folder())
    }

    /// Start recording the received audio (to `path`, or a new file in the recordings folder,
    /// named for the time, dial and mode). If the chosen folder can't be written, as when its
    /// disk isn't connected, the recording goes to the usual one rather than being lost.
    pub fn start_rec(&mut self, path: Option<std::path::PathBuf>) {
        if self.rec.is_some() {
            return;
        }
        let what = match self.mode() {
            Mode::Swl => format!("SWL-{}", self.swl_demod()),
            m => m.name().to_string(),
        };
        let dir = self.rec_folder();
        let mut path =
            path.unwrap_or_else(|| crate::rec::path_in(&dir, utc(), self.dial_hz(), &what));
        let mut made = crate::rec::Recorder::create(&path);
        let usual = crate::rec::usual_folder();
        if let (Err(e), true, Some(name)) = (&made, dir != usual, path.file_name()) {
            if path.parent() == Some(dir.as_path()) {
                let msg = format!("can't record in the folder you chose ({e}); using the usual one");
                path = usual.join(name);
                self.note(&msg);
                made = crate::rec::Recorder::create(&path);
            }
        }
        match made {
            Ok(r) => {
                self.rec = Some(Arc::new(r));
                self.note(&format!("recording to {}", path.display()));
                if self.engine.is_none() {
                    self.status = "Recording starts when you press Start".into();
                }
            }
            Err(e) => self.status = format!("Can't record: {e}"),
        }
    }

    /// Stop recording; the file is complete as it stands.
    pub fn stop_rec(&mut self) {
        if let Some(r) = self.rec.take() {
            if let Some(sh) = &self.shared {
                sh.lock().unwrap().settings.rec = None;
            }
            let msg = format!(
                "recording stopped: {:.0} s in {}{}",
                r.seconds(),
                r.path().display(),
                if r.ok() { "" } else { " (a write failed)" }
            );
            self.note(&msg);
            self.status = msg;
        }
    }

    /// Read the radio's frequency by CAT and make it the dial (for when the knob was turned).
    pub fn cat_read(&mut self) {
        if self.mail_has_radio() {
            return;
        }
        let Some((proto, baud)) = cat_settings(&self.cfg) else {
            self.status = "Choose a radio with CAT first (Radio panel)".into();
            return;
        };
        let port: Result<String, String> = match self.cfg.get("ptt_port", "") {
            p if !p.trim().is_empty() => Ok(p),
            _ => crate::ptt::serial::guess_port(),
        };
        match port.and_then(|p| cat::Cat::open(&p, proto, baud)?.read_freq()) {
            Ok(f) => self.set_freq(Some(f)),
            Err(e) => self.status = format!("CAT: {e}"),
        }
    }

    /// Start the engine on the radio `open` makes (see `dispatch_radio::opener`).
    pub fn start(&mut self, open: Opener) {
        if self.mail_has_radio() {
            return;
        }
        let engine = Engine::start(open, self.settings());
        self.shared = Some(engine.shared());
        self.engine = Some(engine);
        self.status = "Receiving".into();
        if self.replay.is_empty() {
            self.note("started");
        } else {
            self.note("started: replaying recordings (no radio; transmissions go nowhere)");
        }
    }

    pub fn stop(&mut self) {
        if let Some(mut e) = self.engine.take() {
            self.status = "Stopping (finishing any transmission)...".into();
            e.stop();
        }
        self.shared = None;
        self.transmitting = false;
        self.status = "Stopped".into();
        self.note("stopped");
    }

    fn push(&mut self, l: LogLine) {
        let dial = self.dial_hz().map(|h| h as f64 / 1e6).unwrap_or(0.0);
        if let Some(f) = &mut self.log {
            let (d, t) = utc_text(l.t);
            let what = match &l.kind {
                Kind::Rx(h) => format!("Rx {:+3.0} {:+4.1} {:4.0}", h.snr_db, h.dt_s, h.freq_hz),
                Kind::Tx { hz } => format!("Tx           {hz:4.0}"),
                Kind::Js8Msg => "Msg".into(),
                Kind::Dispatch { snr_db, .. } => format!("Rx {snr_db:+3.0}"),
                Kind::Note => "--".into(),
                Kind::Error => "Error".into(),
            };
            let _ = writeln!(f, "{d} {t} {dial:9.6} {} {what} {}", l.mode.name(), l.text);
        }
        let mut i = self.lines.len();
        while i > 0 && self.lines[i - 1].t > l.t + 1e-6 {
            i -= 1;
        }
        self.lines.insert(i, l);
        if self.lines.len() > MAX_LINES {
            self.lines.drain(..MAX_LINES / 10);
        }
    }

    pub fn note(&mut self, text: &str) {
        let mode = self.mode();
        self.push(LogLine {
            t: utc(),
            mode,
            kind: Kind::Note,
            mine: false,
            text: text.into(),
        });
    }

    /// Take new rows and events from the engine.
    pub fn poll(&mut self) {
        // also while the radio is stopped
        self.tak.receive(self.cfg.get("tak_in", "0") == "1", utc());
        self.mail_poll();
        let Some(sh) = self.shared.clone() else {
            return;
        };
        let (rows, events, running, transmitting, level) = {
            let mut g = sh.lock().unwrap();
            g.settings = self.settings();
            self.cw_rx_wpm = g.cw_rx_wpm;
            (
                std::mem::take(&mut g.rows),
                std::mem::take(&mut g.events),
                g.running,
                g.transmitting,
                g.level_dbfs,
            )
        };
        // nobody draws them while the window is hidden
        if self.wf_out.len() > 1000 {
            self.wf_out.drain(..500);
        }
        let nrows = rows.len();
        for (i, r) in rows.into_iter().enumerate() {
            self.wf_out.push(WfItem::Row(r));
            // mark slot boundaries (rows arrive in real time, the last one now)
            let t = utc() - (nrows - 1 - i) as f64 * op::ROW_S;
            let slot = (t / self.mode().slot_s()).floor() as i64;
            if self.mode().slotted() && slot != self.last_slot {
                self.last_slot = slot;
                self.wf_out.push(WfItem::Slot);
            }
        }
        self.transmitting = transmitting;
        self.level_dbfs = level;
        for e in events {
            match &e {
                Event::Decode(h) if h.mode.is_ftx() => self.tak.on_ftx(h),
                Event::Js8(m) => self.tak.on_js8(m),
                Event::Station { t, ev } => self.tak.on_dispatch(*t, ev),
                _ => {}
            }
            self.event(e);
        }
        let s = self.tak_settings();
        self.tak.prune(s.hours, utc());
        // recordings being replayed are not news: keep them off other people's maps
        if self.replay.is_empty() {
            self.tak.sync(&s, utc());
        }
        if !running && self.engine.is_some() {
            self.engine = None;
            self.shared = None;
            self.status = "Stopped (see the error above)".into();
        }
    }

    fn event(&mut self, e: Event) {
        let mode = self.mode();
        match e {
            Event::Decode(h) => {
                use dispatch_modes::js8::message::TYPE_FIRST;
                // a later frame of a JS8 message to us counts as ours too
                let cont = h.mode == Mode::Js8
                    && h.itype & TYPE_FIRST == 0
                    && self
                        .js8_partial
                        .iter()
                        .any(|(f, _, m)| *m && (f - h.freq_hz).abs() < 10.0);
                let mine = cont || self.is_for_me(&h.text);
                if mine && !self.is_from_me(&h.text) {
                    self.new_for_me = true;
                }
                if h.mode == Mode::Js8 {
                    self.js8_assemble(&h);
                }
                self.push(LogLine {
                    t: h.t,
                    mode: h.mode,
                    text: h.text.clone(),
                    kind: Kind::Rx(h),
                    mine,
                });
            }
            Event::Tx {
                t,
                mode,
                hz,
                text,
                auto,
            } => {
                self.wf_out.push(WfItem::Tx);
                let text = if auto { format!("[auto] {text}") } else { text };
                self.status = format!("Transmitting: {text}");
                self.push(LogLine {
                    t,
                    mode,
                    kind: Kind::Tx { hz },
                    text,
                    mine: false,
                });
            }
            Event::TxDone => self.status = "Receiving".into(),
            Event::Note(s) => self.push(LogLine {
                t: utc(),
                mode,
                kind: Kind::Note,
                mine: false,
                text: s,
            }),
            Event::Text(s) => {
                self.rtty_text.push_str(&s);
                if self.rtty_text.len() > 40_000 {
                    let cut = self.rtty_text.len() - 30_000;
                    let cut = (cut..self.rtty_text.len())
                        .find(|&i| self.rtty_text.is_char_boundary(i))
                        .unwrap_or(cut);
                    self.rtty_text.drain(..cut);
                }
                let me = self.cfg.get("call", "").to_ascii_uppercase();
                if !me.is_empty()
                    && self.rtty_text[self.rtty_text.len().saturating_sub(200)..].contains(&me)
                    && s.contains(char::is_whitespace)
                {
                    self.new_for_me = true;
                }
            }
            Event::Station { t, ev } => self.station_event(t, ev),
            Event::Js8(m) => {
                // the whole message, when it took several frames (or failed its checksum)
                if m.frames > 1 || !m.ok {
                    let mine = self.is_for_me(&m.display)
                        || m.to
                            .as_deref()
                            .is_some_and(|to| self.groups().iter().any(|g| g == to));
                    if mine {
                        self.new_for_me = true;
                    }
                    self.push(LogLine {
                        t: m.t,
                        mode: Mode::Js8,
                        kind: Kind::Js8Msg,
                        text: m.display,
                        mine,
                    });
                }
            }
            Event::AutoTx { text, even } => {
                self.dx = text.split_whitespace().next().unwrap_or("").to_string();
                self.tx_text = text.clone();
                self.tx_even = even;
                self.status = format!("Auto-sequencing: {text}");
            }
            Event::Error(s) => {
                self.status = format!("Error: {s}");
                self.push(LogLine {
                    t: utc(),
                    mode,
                    kind: Kind::Error,
                    text: s,
                    mine: false,
                })
            }
        }
    }

    /// Something the Dispatch station did or heard.
    fn station_event(&mut self, t: f64, ev: crate::station::Event) {
        use crate::station::Event as S;
        let me = self.cfg.get("call", "").to_ascii_uppercase();
        let to_me = |s: &str| !me.is_empty() && s.contains(&format!("> {me} "));
        let (kind, text, mine) = match ev {
            S::Note(s) => (Kind::Note, s, false),
            S::Sent(s) => (Kind::Tx { hz: 1000.0 }, s, false),
            S::HeardShort { desc, snr_db } => {
                let from = desc.split_whitespace().nth(1).map(str::to_string);
                let mine = to_me(&format!("{desc} "));
                (Kind::Dispatch { snr_db, from }, desc, mine)
            }
            S::HeardData {
                from,
                to,
                part,
                more,
                text,
                snr_db,
            } => {
                let mine = to.as_deref() == Some(me.as_str()) && !me.is_empty();
                let line = format!(
                    "{from} > {} part {part}{}: {text}",
                    to.as_deref().unwrap_or("all"),
                    if more { "+" } else { "" }
                );
                (
                    Kind::Dispatch {
                        snr_db,
                        from: Some(from),
                    },
                    line,
                    mine,
                )
            }
            S::Message { from, text } => (
                Kind::Dispatch {
                    snr_db: f64::NAN,
                    from: Some(from.clone()),
                },
                format!("MESSAGE from {from}: {text}"),
                true,
            ),
            S::Done { outcome, slots } => (
                Kind::Note,
                format!("{outcome:?} after {slots} slot(s)"),
                false,
            ),
        };
        if matches!(kind, Kind::Tx { .. }) {
            self.wf_out.push(WfItem::Tx);
        }
        if mine {
            self.new_for_me = true;
        }
        self.push(LogLine {
            t,
            mode: Mode::Dispatch,
            kind,
            text,
            mine,
        });
    }

    /// JS8 frames of one message arrive in consecutive slots at about the same frequency; keep
    /// track of messages in progress so later frames of one to us are marked too. (The whole
    /// message comes from the engine as `Event::Js8`.)
    fn js8_assemble(&mut self, h: &Heard) {
        use dispatch_modes::js8::message::{TYPE_FIRST, TYPE_LAST};
        let near = |f: f64| (f - h.freq_hz).abs() < 10.0;
        if h.itype & TYPE_FIRST != 0 {
            self.js8_partial.retain(|(f, _, _)| !near(*f));
            if h.itype & TYPE_LAST != 0 {
                return; // a single-frame message: its line says it all
            }
            let mine = self.is_for_me(&h.text);
            self.js8_partial.push((h.freq_hz, h.text.clone(), mine));
            return;
        }
        let Some(i) = self.js8_partial.iter().position(|(f, _, _)| near(*f)) else {
            return;
        };
        self.js8_partial[i].1.push_str(&h.text);
        if h.itype & TYPE_LAST != 0 {
            self.js8_partial.remove(i);
        }
    }

    /// Where reports go on a TAK map (the "TAK map" part of the Radio panel).
    pub fn tak_settings(&self) -> TakSettings {
        let addr = self.cfg.get("tak_addr", "");
        let addr = addr.trim();
        TakSettings {
            on: self.cfg.get("tak", "0") == "1",
            addr: if addr.is_empty() {
                MESH.to_string()
            } else if addr.contains(':') {
                addr.to_string()
            } else {
                format!("{addr}:4242") // ATAK's usual UDP input
            },
            stations: self.cfg.get("tak_stations", "0") == "1",
            hours: self
                .cfg
                .get("tak_hours", "24")
                .parse()
                .unwrap_or(24.0f64)
                .clamp(1.0, 168.0),
        }
    }

    /// Send TAK a test marker at our grid.
    pub fn tak_test(&mut self) {
        let s = self.tak_settings();
        let grid = self.cfg.get("grid", "");
        self.status = match self.tak.test(&s, &grid, utc()) {
            Ok(()) => format!("TAK test marker sent to {}", s.addr),
            Err(e) => format!("TAK: {e}"),
        };
    }

    /// Take our markers off the TAK maps.
    pub fn tak_remove(&mut self) {
        let s = self.tak_settings();
        let n = self.tak.remove_all(&s, utc());
        self.status = format!("TAK: asked {} to remove {n} marker(s)", s.addr);
    }

    /// Start a report (see `report::MENU`), keeping the station or group it is addressed to.
    pub fn start_report(&mut self, tag: &str, status: &str) {
        let r = crate::report::template(tag, status, &self.cfg.get("grid", ""), utc());
        let to = self.tx_text.split_whitespace().next().unwrap_or("");
        self.tx_text = if op::is_call(to) || to.starts_with('@') {
            format!("{to} {r}")
        } else {
            r
        };
    }

    pub fn send(&mut self) {
        let text = crate::report::tidy(&self.tx_text.trim().to_ascii_uppercase());
        if text.is_empty() {
            return;
        }
        if self.mode().rx_only() {
            self.status = "SWL is receive only: choose a transmitting mode to send".into();
            return;
        }
        let Some(sh) = &self.shared else {
            self.status = "Press Start first".into();
            return;
        };
        if self.cfg.get("call", "").trim().is_empty() {
            self.status = "Set your callsign first (Radio panel)".into();
            return;
        }
        let mut g = sh.lock().unwrap();
        g.halt = false;
        g.tx = Some(TxRequest {
            text: text.clone(),
            repeat: self.repeat,
            ..Default::default()
        });
        drop(g);
        let when = match self.mode() {
            Mode::Ft8 if self.tx_even => "next even period (:00/:30)",
            Mode::Ft8 => "next odd period (:15/:45)",
            Mode::Ft4 if self.tx_even => "next even period",
            Mode::Ft4 => "next odd period",
            Mode::Js8 => "next slot",
            Mode::Rtty | Mode::Cw => "air now",
            Mode::Swl => "never (receive only)",
            Mode::Dispatch if self.cfg.get("check", "1") == "1" => {
                "air after two clear slots (channel check)"
            }
            Mode::Dispatch => "next 30 s slot",
        };
        self.status = format!("Queued for the {when}: {text}");
    }

    pub fn halt(&mut self) {
        if let Some(modem) = self.mail.modem() {
            self.mail.stop();
            self.status = match modem {
                "ARDOP" => "Transmission halted, and the contact dropped",
                _ => "Halting: Mercury tells the other station, then stops",
            }
            .into();
            return;
        }
        if let Some(sh) = &self.shared {
            sh.lock().unwrap().halt = true;
        }
        self.status = match self.mode() {
            Mode::Rtty | Mode::Cw => "Transmission halted",
            _ => "Halting after the current frame",
        }
        .into();
    }

    /// A decode was clicked: set up the reply (double click: send it too).
    pub fn reply_to(&mut self, h: &Heard, send: bool) {
        match h.mode {
            Mode::Ft8 | Mode::Ft4 => {
                let me = self.cfg.get("call", "");
                if let Some((dx, msg)) =
                    op::ft8_reply(&h.text, &me, &self.cfg.get("grid", ""), h.snr_db)
                {
                    self.dx = dx;
                    self.tx_text = msg;
                    self.tx_even = !op::is_even_in(h.t, h.mode.slot_s());
                    if send {
                        self.send();
                    }
                }
            }
            Mode::Js8 => {
                let me = self.cfg.get("call", "");
                if let Some(msg) = op::js8_reply(&h.text, &me, &self.groups(), h.snr_db) {
                    self.dx = op::js8_sender(&h.text).unwrap_or_default();
                    self.tx_text = msg;
                    if send {
                        self.send();
                    }
                }
            }
            Mode::Rtty | Mode::Cw | Mode::Dispatch | Mode::Swl => {}
        }
    }

    /// Choose the radio model: sets the keying profile and CAT rate to suit it.
    pub fn set_radio(&mut self, id: &str) {
        let Some(r) = crate::radios::find(id) else {
            return;
        };
        let lite = self.cfg.get("rig", "auto") == "digirig-lite";
        self.cfg.set("radio", r.id);
        self.cfg.set("rig", r.rig(lite));
        self.cfg.set("cat_proto", "");
        if r.proto.is_some() {
            self.cfg.set("cat_baud", r.baud);
        }
        self.cfg.save();
        self.status = format!("{} chosen; Stop and Start to use it", r.name);
    }

    /// Read the radio's frequency by CAT, to check the connection.
    pub fn cat_test(&mut self) {
        if self.mail_has_radio() {
            return;
        }
        let Some((proto, baud)) = cat_settings(&self.cfg) else {
            self.status = "Choose a radio with CAT first".into();
            return;
        };
        let port: Result<String, String> = match self.cfg.get("ptt_port", "") {
            p if !p.trim().is_empty() => Ok(p),
            _ => crate::ptt::serial::guess_port(),
        };
        let r = port.and_then(|p| {
            let mut c = cat::Cat::open(&p, proto, baud)?;
            c.read_freq().map(|f| (p, f))
        });
        self.status = match r {
            Ok((p, f)) => {
                // CAT works: from now on the radio follows mode and band changes (unless the
                // operator has turned that off)
                if self.cfg.get("cat_auto", "").is_empty() {
                    self.cfg.set("cat_auto", "1");
                    self.cfg.save();
                }
                format!(
                    "CAT works: {:.4} MHz on {p} ({} at {baud}){}",
                    f as f64 / 1e6,
                    proto.key(),
                    if self.cat_auto() {
                        "; the radio now follows mode and band"
                    } else {
                        ""
                    }
                )
            }
            Err(e) => format!("CAT: {e}"),
        };
    }

    /// Tune the radio by CAT whenever the mode or band changes (and at Start).
    pub fn cat_auto(&self) -> bool {
        self.cfg.get("cat_auto", "0") == "1" && cat_settings(&self.cfg).is_some()
    }

    pub fn cat_tune(&mut self) {
        if let Some(hz) = self.dial_hz() {
            self.cat_tune_to(hz, self.cat_mode());
        }
    }

    /// Set the radio to `hz` by CAT; false (and says why) if that failed.
    pub(crate) fn cat_tune_to(&mut self, hz: u64, rm: cat::RigMode) -> bool {
        if self.mail_has_radio() {
            return false;
        }
        let port: Result<String, String> = match self.cfg.get("ptt_port", "") {
            p if !p.trim().is_empty() => Ok(p),
            _ => crate::ptt::serial::guess_port(),
        };
        let Some((proto, baud)) = cat_settings(&self.cfg) else {
            self.status = "Choose your radio first (Radio panel): it has no CAT here".into();
            return false;
        };
        let r = port.and_then(|p| {
            let mut c = cat::Cat::open(&p, proto, baud)?;
            c.tune_in(hz, rm)
        });
        match r {
            Ok(got) => {
                self.status = format!("Radio on {:.4} MHz, {}", got as f64 / 1e6, rm.name());
                true
            }
            Err(e) => {
                self.status = format!("CAT: {e}");
                let mode = self.mode();
                self.push(LogLine {
                    t: utc(),
                    mode,
                    kind: Kind::Error,
                    text: format!("CAT tune failed: {e}"),
                    mine: false,
                });
                false
            }
        }
    }

    /// SNR we last heard `call` at.
    pub fn last_snr(&self, call: &str) -> Option<f64> {
        self.lines.iter().rev().find_map(|l| match &l.kind {
            Kind::Rx(h) if op::js8_sender(&h.text).as_deref() == Some(call) => Some(h.snr_db),
            Kind::Rx(h)
                if h.mode == Mode::Ft8 && h.text.split_whitespace().nth(1) == Some(call) =>
            {
                Some(h.snr_db)
            }
            _ => None,
        })
    }

    /// A line was clicked (double: and send): set up the reply.
    pub fn clicked_line(&mut self, (i, send): (usize, bool)) {
        {
            let l = &self.lines[i];
            let h = match &l.kind {
                Kind::Rx(h) => Some(h.clone()),
                // an assembled JS8 message: reply as to its last frame, with the whole text
                Kind::Js8Msg => self.lines[..i].iter().rev().find_map(|p| match &p.kind {
                    Kind::Rx(h) if h.mode == Mode::Js8 && h.t <= l.t => Some(Heard {
                        text: l.text.clone(),
                        ..h.clone()
                    }),
                    _ => None,
                }),
                Kind::Dispatch { from: Some(f), .. } => {
                    if *f != self.cfg.get("call", "").to_ascii_uppercase() {
                        self.dx = f.clone();
                        self.tx_text = format!("{f} ");
                    }
                    None
                }
                _ => None,
            };
            if let Some(h) = h {
                self.reply_to(&h, send);
            }
        }
    }

    /// Work on the message store: the engine's while it runs, else the file.
    pub fn with_inbox<R>(&self, f: impl FnOnce(&mut crate::inbox::Inbox) -> R) -> R {
        match &self.shared {
            Some(sh) => f(&mut sh.lock().unwrap().inbox),
            None => f(&mut crate::inbox::Inbox::open(Some(
                &conf_dir().join("inbox.txt"),
            ))),
        }
    }

    /// Frequency the DX station was last heard on.
    pub fn dx_freq(&self) -> Option<f64> {
        if self.dx.is_empty() {
            return None;
        }
        self.lines.iter().rev().find_map(|l| match &l.kind {
            Kind::Rx(h) if h.text.split_whitespace().any(|w| w == self.dx) => Some(h.freq_hz),
            _ => None,
        })
    }
}
#[cfg(test)]
mod tests {
    use super::utc_text;

    #[test]
    fn dates() {
        assert_eq!(utc_text(0.0), ("1970-01-01".into(), "00:00:00".into()));
        assert_eq!(
            utc_text(1_795_566_177.9),
            ("2026-11-25".into(), "00:22:57".into())
        );
        assert_eq!(utc_text(951_782_400.0).0, "2000-02-29");
    }
}
