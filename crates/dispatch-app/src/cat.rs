// SPDX-License-Identifier: GPL-3.0-or-later
//! Band presets and CAT control (frequency, data mode, PTT) over a serial port (the Digirig
//! Mobile's, or a radio's own USB), without third-party crates. Protocols:
//!
//! - Yaesu 5-byte (FT-817/818/857/897): 8 data bits, 2 stop bits; frequency as 8 BCD digits of
//!   10 Hz. The DATA jack only carries audio in DIG mode, so tuning selects DIG.
//! - Yaesu text (FT-891/991/710/DX10): `FA014074000;`, data mode `MD0C;` (DATA-U), `TX1;`/`TX0;`.
//! - Kenwood (TS-480/590/2000/870, Lab599 TX-500): `FA00014074000;`, `MD2;`, `TX;`/`RX;`.
//! - Elecraft (K3, KX2, KX3): Kenwood's commands, data mode `MD6;` with `DT0;` (DATA A).
//! - Icom CI-V: frames `FE FE <radio> E0 <cmd> ... FD`; frequency as 10 BCD digits of 1 Hz,
//!   least significant pair first; `06 01` USB, `1A 06 01 01` data mode, `1C 00 01/00` PTT.
//!
//! For listening (SWL) the radio is set to AM, USB or LSB instead of its data mode: Yaesu 5-byte
//! 0x04 / 0x01 / 0x00, Yaesu text `MD05;` / `MD02;` / `MD01;`, Kenwood and Elecraft `MD5;` /
//! `MD2;` / `MD1;`, CI-V `06 02` / `06 01` / `06 00` with data mode off.

use crate::ptt::serial::Port;
use crate::ptt::Line;

/// Dial frequencies (USB / DIG USER-U), Hz.
pub const PRESETS: &[(&str, &str, u64, &str)] = &[
    // FT8: WSJT-X's defaults
    ("ft8", "160m", 1_840_000, ""),
    ("ft8", "80m", 3_573_000, ""),
    ("ft8", "60m", 5_357_000, "US: channel use rules apply"),
    ("ft8", "40m", 7_074_000, ""),
    ("ft8", "30m", 10_136_000, ""),
    ("ft8", "20m", 14_074_000, ""),
    ("ft8", "17m", 18_100_000, ""),
    ("ft8", "15m", 21_074_000, ""),
    ("ft8", "12m", 24_915_000, ""),
    ("ft8", "10m", 28_074_000, ""),
    ("ft8", "6m", 50_313_000, ""),
    // FT4: WSJT-X's defaults
    ("ft4", "80m", 3_575_000, ""),
    ("ft4", "40m", 7_047_500, ""),
    ("ft4", "30m", 10_140_000, ""),
    ("ft4", "20m", 14_080_000, ""),
    ("ft4", "17m", 18_104_000, ""),
    ("ft4", "15m", 21_140_000, ""),
    ("ft4", "12m", 24_919_000, ""),
    ("ft4", "10m", 28_180_000, ""),
    ("ft4", "6m", 50_318_000, ""),
    // JS8: JS8Call's defaults
    ("js8", "160m", 1_842_000, ""),
    ("js8", "80m", 3_578_000, ""),
    ("js8", "40m", 7_078_000, ""),
    ("js8", "30m", 10_130_000, ""),
    ("js8", "20m", 14_078_000, ""),
    ("js8", "17m", 18_104_000, ""),
    ("js8", "15m", 21_078_000, ""),
    ("js8", "12m", 24_922_000, ""),
    ("js8", "10m", 28_078_000, ""),
    ("js8", "6m", 50_318_000, ""),
    // RTTY: where activity usually is (contests spread wider)
    ("rtty", "80m", 3_590_000, "activity centre; tune to the signal"),
    ("rtty", "40m", 7_080_000, "activity centre; tune to the signal"),
    ("rtty", "20m", 14_080_000, "activity centre; tune to the signal"),
    ("rtty", "17m", 18_100_000, "activity centre; tune to the signal"),
    ("rtty", "15m", 21_080_000, "activity centre; tune to the signal"),
    ("rtty", "12m", 24_920_000, "activity centre; tune to the signal"),
    ("rtty", "10m", 28_080_000, "activity centre; tune to the signal"),
    // CW: QRP calling frequencies; the tone (TX offset, 700 Hz by default) adds to the dial
    ("cw", "160m", 1_810_000, "QRP calling; tune to the signal"),
    ("cw", "80m", 3_560_000, "QRP calling; tune to the signal"),
    ("cw", "40m", 7_030_000, "QRP calling; tune to the signal"),
    ("cw", "30m", 10_106_000, "QRP calling; tune to the signal"),
    ("cw", "20m", 14_060_000, "QRP calling; tune to the signal"),
    ("cw", "17m", 18_086_000, "QRP calling; tune to the signal"),
    ("cw", "15m", 21_060_000, "QRP calling; tune to the signal"),
    ("cw", "12m", 24_906_000, "QRP calling; tune to the signal"),
    ("cw", "10m", 28_060_000, "QRP calling; tune to the signal"),
    ("cw", "6m", 50_090_000, "calling; tune to the signal"),
    // Calling frequencies (SPEC.md 8.12), in step with FT8 at .074 and JS8 at .078: the signal
    // (dial + 1000..1500 Hz) is in the data segments; automatic replies there are short frames
    // under 500 Hz (SPEC.md 2.6).
    (
        "dispatch",
        "40m",
        7_084_000,
        "calling; signal 7.0850-7.0855 MHz",
    ),
    (
        "dispatch",
        "20m",
        14_084_000,
        "calling; signal 14.0850-14.0855 MHz",
    ),
    // SWL: the middle of each broadcast band (the radio in AM); WWV/WWVH time stations
    ("swl", "MW", 1_000_000, "AM broadcast 530-1700 kHz"),
    ("swl", "120m", 2_400_000, "tropical band 2300-2495 kHz"),
    ("swl", "90m", 3_300_000, "tropical band 3200-3400 kHz"),
    ("swl", "75m", 3_950_000, "3900-4000 kHz"),
    ("swl", "60m", 4_900_000, "tropical band 4750-5060 kHz"),
    ("swl", "WWV 5", 5_000_000, "WWV / WWVH time signals"),
    ("swl", "49m", 6_050_000, "5900-6200 kHz"),
    ("swl", "41m", 7_350_000, "7200-7450 kHz"),
    ("swl", "31m", 9_650_000, "9400-9900 kHz"),
    ("swl", "WWV 10", 10_000_000, "WWV / WWVH time signals"),
    ("swl", "25m", 11_850_000, "11600-12100 kHz"),
    ("swl", "22m", 13_700_000, "13570-13870 kHz"),
    ("swl", "WWV 15", 15_000_000, "WWV / WWVH time signals"),
    ("swl", "19m", 15_450_000, "15100-15800 kHz"),
    ("swl", "16m", 17_700_000, "17480-17900 kHz"),
    ("swl", "13m", 21_650_000, "21450-21850 kHz"),
    ("swl", "11m", 25_850_000, "25670-26100 kHz"),
];

/// The bands with presets for `mode` ("ft8", "swl" ...), in order.
pub fn bands(mode: &str) -> Vec<&'static str> {
    PRESETS
        .iter()
        .filter(|p| p.0 == mode)
        .map(|p| p.1)
        .collect()
}

/// The note on a preset ("" if none).
pub fn preset_note(mode: &str, band: &str) -> &'static str {
    PRESETS
        .iter()
        .find(|p| p.0 == mode && p.1 == band)
        .map_or("", |p| p.3)
}

/// The radio's mode: its data mode (DIG with USER-U, DATA-U ...) for the digital modes and CW
/// (an audio tone), or AM, USB or LSB for listening.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RigMode {
    Data,
    Am,
    Usb,
    Lsb,
}

impl RigMode {
    pub fn name(self) -> &'static str {
        match self {
            RigMode::Data => "data mode",
            RigMode::Am => "AM",
            RigMode::Usb => "USB",
            RigMode::Lsb => "LSB",
        }
    }
}

pub fn preset(mode: &str, band: &str) -> Option<u64> {
    PRESETS
        .iter()
        .find(|p| p.0 == mode && p.1 == band)
        .map(|p| p.2)
}

/// Yaesu mode codes for CAT command 0x07.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Lsb = 0x00,
    Usb = 0x01,
    Am = 0x04,
    Dig = 0x0a,
}

/// Frequency in Hz -> 4 BCD bytes of 10 Hz units.
pub fn freq_bcd(hz: u64) -> [u8; 4] {
    let mut v = hz / 10;
    let mut b = [0u8; 4];
    for i in (0..4).rev() {
        let lo = (v % 10) as u8;
        v /= 10;
        let hi = (v % 10) as u8;
        v /= 10;
        b[i] = hi << 4 | lo;
    }
    b
}

pub fn bcd_freq(b: &[u8]) -> u64 {
    b.iter().fold(0u64, |a, &x| {
        a * 100 + (x >> 4) as u64 * 10 + (x & 15) as u64
    }) * 10
}

pub fn cmd_set_freq(hz: u64) -> [u8; 5] {
    let f = freq_bcd(hz);
    [f[0], f[1], f[2], f[3], 0x01]
}

pub fn cmd_set_mode(m: Mode) -> [u8; 5] {
    [m as u8, 0, 0, 0, 0x07]
}

pub const CMD_READ: [u8; 5] = [0, 0, 0, 0, 0x03];

/// Open the radio's CAT port (the Digirig Mobile serial port), releasing RTS and DTR.
pub fn open(port: &str, baud: u32) -> Result<Port, String> {
    let mut p = Port::open(port)?;
    p.set(Line::Rts, false)?;
    p.set(Line::Dtr, false)?;
    p.configure(baud, 2)?;
    Ok(p)
}

/// A CAT protocol.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Proto {
    Yaesu5,
    YaesuText,
    Kenwood,
    Elecraft,
    /// Icom CI-V with the radio's address.
    CiV(u8),
}

impl Proto {
    /// Settings value: "yaesu5", "yaesu", "kenwood", "elecraft", "civ:94".
    pub fn parse(s: &str) -> Option<Proto> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "yaesu5" => Proto::Yaesu5,
            "yaesu" | "yaesu-text" => Proto::YaesuText,
            "kenwood" => Proto::Kenwood,
            "elecraft" => Proto::Elecraft,
            v => Proto::CiV(u8::from_str_radix(v.strip_prefix("civ:")?, 16).ok()?),
        })
    }
    pub fn key(self) -> String {
        match self {
            Proto::Yaesu5 => "yaesu5".into(),
            Proto::YaesuText => "yaesu".into(),
            Proto::Kenwood => "kenwood".into(),
            Proto::Elecraft => "elecraft".into(),
            Proto::CiV(a) => format!("civ:{a:02X}"),
        }
    }
    fn stop_bits(self) -> u8 {
        match self {
            Proto::Yaesu5 | Proto::YaesuText => 2,
            _ => 1,
        }
    }
}

/// CI-V frame to the radio at `addr` from the controller (E0).
pub fn civ_frame(addr: u8, body: &[u8]) -> Vec<u8> {
    let mut v = vec![0xFE, 0xFE, addr, 0xE0];
    v.extend_from_slice(body);
    v.push(0xFD);
    v
}

/// Frequency as CI-V's 5 bytes: 10 BCD digits of 1 Hz, least significant pair first.
pub fn civ_freq(hz: u64) -> [u8; 5] {
    let mut v = hz;
    let mut b = [0u8; 5];
    for x in b.iter_mut() {
        let lo = (v % 10) as u8;
        v /= 10;
        let hi = (v % 10) as u8;
        v /= 10;
        *x = hi << 4 | lo;
    }
    b
}

pub fn civ_freq_hz(b: &[u8]) -> u64 {
    b.iter().rev().fold(0u64, |a, &x| {
        a * 100 + (x >> 4) as u64 * 10 + (x & 15) as u64
    })
}

/// The commands that set `hz` and the data mode, in order.
pub fn set_commands(proto: Proto, hz: u64) -> Vec<Vec<u8>> {
    set_commands_in(proto, hz, RigMode::Data)
}

/// The commands that set the dial to `hz` and the radio's mode to `m`.
pub fn set_commands_in(proto: Proto, hz: u64, m: RigMode) -> Vec<Vec<u8>> {
    match proto {
        Proto::Yaesu5 => {
            let ym = match m {
                RigMode::Data => Mode::Dig,
                RigMode::Am => Mode::Am,
                RigMode::Usb => Mode::Usb,
                RigMode::Lsb => Mode::Lsb,
            };
            vec![cmd_set_freq(hz).to_vec(), cmd_set_mode(ym).to_vec()]
        }
        Proto::YaesuText => {
            let md: &[u8] = match m {
                RigMode::Data => b"MD0C;",
                RigMode::Am => b"MD05;",
                RigMode::Usb => b"MD02;",
                RigMode::Lsb => b"MD01;",
            };
            vec![format!("FA{hz:09};").into_bytes(), md.to_vec()]
        }
        Proto::Kenwood => {
            let md: &[u8] = match m {
                RigMode::Data => b"MD2;",
                RigMode::Am => b"MD5;",
                RigMode::Usb => b"MD2;",
                RigMode::Lsb => b"MD1;",
            };
            vec![format!("FA{hz:011};").into_bytes(), md.to_vec()]
        }
        Proto::Elecraft => {
            let mut v = vec![format!("FA{hz:011};").into_bytes()];
            match m {
                RigMode::Data => {
                    v.push(b"MD6;".to_vec());
                    v.push(b"DT0;".to_vec());
                }
                RigMode::Am => v.push(b"MD5;".to_vec()),
                RigMode::Usb => v.push(b"MD2;".to_vec()),
                RigMode::Lsb => v.push(b"MD1;".to_vec()),
            }
            v
        }
        Proto::CiV(a) => {
            let mut f = vec![0x05];
            f.extend_from_slice(&civ_freq(hz));
            let (md, data) = match m {
                RigMode::Data => (0x01, 0x01),
                RigMode::Am => (0x02, 0x00),
                RigMode::Usb => (0x01, 0x00),
                RigMode::Lsb => (0x00, 0x00),
            };
            vec![
                civ_frame(a, &f),
                civ_frame(a, &[0x06, md, 0x01]),
                civ_frame(a, &[0x1A, 0x06, data, data]),
            ]
        }
    }
}

/// The PTT command.
pub fn ptt_command(proto: Proto, on: bool) -> Vec<u8> {
    match proto {
        Proto::Yaesu5 => vec![0, 0, 0, 0, if on { 0x08 } else { 0x88 }],
        Proto::YaesuText => {
            if on {
                b"TX1;".to_vec()
            } else {
                b"TX0;".to_vec()
            }
        }
        Proto::Kenwood | Proto::Elecraft => {
            if on {
                b"TX;".to_vec()
            } else {
                b"RX;".to_vec()
            }
        }
        Proto::CiV(a) => civ_frame(a, &[0x1C, 0x00, on as u8]),
    }
}

/// A radio under CAT control.
pub struct Cat {
    pub port: Port,
    pub proto: Proto,
}

impl Cat {
    /// Open the port at `baud`, releasing RTS and DTR (RTS is the Digirig's PTT).
    pub fn open(port: &str, proto: Proto, baud: u32) -> Result<Cat, String> {
        let mut p = Port::open(port)?;
        // a radio's own USB port may not have control lines; that is fine
        let _ = p.set(Line::Rts, false);
        let _ = p.set(Line::Dtr, false);
        p.configure(baud, proto.stop_bits())?;
        Ok(Cat { port: p, proto })
    }

    /// Read text up to `;` (Yaesu text, Kenwood, Elecraft).
    fn read_until_semicolon(&mut self, ms: u64) -> Result<String, String> {
        let t = std::time::Instant::now();
        let mut out = Vec::new();
        loop {
            if let Ok(b) = self.port.read_exact(1, 20) {
                out.push(b[0]);
                if b[0] == b';' {
                    return Ok(String::from_utf8_lossy(&out).into_owned());
                }
            }
            if t.elapsed().as_millis() as u64 > ms {
                return Err(format!(
                    "{}: no reply from the radio (check the CAT rate in the radio and here, and the cable)",
                    self.port.name()
                ));
            }
        }
    }

    /// The radio's dial frequency.
    pub fn read_freq(&mut self) -> Result<u64, String> {
        self.port.drain();
        match self.proto {
            Proto::Yaesu5 => {
                self.port.write_all(&CMD_READ)?;
                let r = self.port.read_exact(5, 500)?;
                Ok(bcd_freq(&r[..4]))
            }
            Proto::YaesuText | Proto::Kenwood | Proto::Elecraft => {
                self.port.write_all(b"FA;")?;
                // skip anything that is not the FA reply (an echo, or "?;")
                for _ in 0..4 {
                    let r = self.read_until_semicolon(600)?;
                    if let Some(d) = r.trim_end_matches(';').rsplit("FA").next() {
                        if let Ok(hz) = d.trim().parse::<u64>() {
                            if r.contains("FA") && hz > 0 {
                                return Ok(hz);
                            }
                        }
                    }
                }
                Err(format!(
                    "{}: no frequency in the radio's reply",
                    self.port.name()
                ))
            }
            Proto::CiV(a) => {
                self.port.write_all(&civ_frame(a, &[0x03]))?;
                let t = std::time::Instant::now();
                let mut buf: Vec<u8> = Vec::new();
                while t.elapsed().as_millis() < 800 {
                    if let Ok(b) = self.port.read_exact(1, 20) {
                        buf.push(b[0]);
                        // a frame from the radio to us: FE FE E0 <addr> 03 f0..f4 FD
                        if b[0] == 0xFD {
                            if let Some(p) = buf
                                .windows(5)
                                .rposition(|w| w == [0xFE, 0xFE, 0xE0, a, 0x03])
                            {
                                let f = &buf[p + 5..buf.len() - 1];
                                if f.len() == 5 {
                                    return Ok(civ_freq_hz(f));
                                }
                            }
                        }
                    }
                }
                Err(format!(
                    "{}: no CI-V reply from address {a:02X}h (check the address, CI-V rate and cable)",
                    self.port.name()
                ))
            }
        }
    }

    /// Set the dial frequency and the data mode; returns the frequency the radio reports.
    pub fn tune(&mut self, hz: u64) -> Result<u64, String> {
        self.tune_in(hz, RigMode::Data)
    }

    /// Set the dial and the radio's mode; returns the frequency read back.
    pub fn tune_in(&mut self, hz: u64, m: RigMode) -> Result<u64, String> {
        for c in set_commands_in(self.proto, hz, m) {
            self.port.write_all(&c)?;
            std::thread::sleep(std::time::Duration::from_millis(80));
        }
        self.read_freq()
    }

    pub fn ptt(&mut self, on: bool) -> Result<(), String> {
        self.port.write_all(&ptt_command(self.proto, on))
    }
}

/// Try each rate, stop-bit setting and DTR state with the read command; report what comes back
/// (RTS, the Digirig's PTT, is always released).
pub fn probe(port: &str) -> Vec<String> {
    let mut out = Vec::new();
    for baud in [4800, 9600, 38400] {
        for stop in [2u8, 1] {
            for dtr in [false, true] {
                let r = (|| -> Result<Vec<u8>, String> {
                    let mut p = open(port, baud)?;
                    p.configure(baud, stop)?;
                    p.set(Line::Dtr, dtr)?;
                    std::thread::sleep(std::time::Duration::from_millis(150));
                    p.drain();
                    p.write_all(&CMD_READ)?;
                    p.read_exact(5, 400)
                })();
                let tag = format!(
                    "{baud:>5} baud, {stop} stop, DTR {}",
                    if dtr { "on " } else { "off" }
                );
                out.push(match r {
                    Ok(b) => format!(
                        "{tag}: reply {:02x?} = {:.4} MHz, mode 0x{:02x}",
                        b,
                        bcd_freq(&b[..4]) as f64 / 1e6,
                        b[4]
                    ),
                    Err(e) => format!("{tag}: {}", e.split(": ").last().unwrap_or(&e)),
                });
            }
        }
    }
    out
}

/// Set frequency and mode, then read them back. Returns the frequency the radio reports.
pub fn tune(p: &mut Port, hz: u64, mode: Mode) -> Result<u64, String> {
    p.write_all(&cmd_set_freq(hz))?;
    std::thread::sleep(std::time::Duration::from_millis(60));
    p.write_all(&cmd_set_mode(mode))?;
    std::thread::sleep(std::time::Duration::from_millis(60));
    p.drain();
    p.write_all(&CMD_READ)?;
    let r = p.read_exact(5, 500)?;
    Ok(bcd_freq(&r[..4]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bcd() {
        assert_eq!(freq_bcd(14_250_000), [0x01, 0x42, 0x50, 0x00]);
        assert_eq!(freq_bcd(7_074_000), [0x00, 0x70, 0x74, 0x00]);
        assert_eq!(bcd_freq(&[0x01, 0x40, 0x74, 0x00]), 14_074_000);
        assert_eq!(cmd_set_mode(Mode::Dig), [0x0a, 0, 0, 0, 0x07]);
        for (_, _, f, _) in PRESETS {
            assert_eq!(bcd_freq(&freq_bcd(*f)), *f);
        }
    }

    #[test]
    fn protocols() {
        assert_eq!(civ_freq(7_074_000), [0x00, 0x40, 0x07, 0x07, 0x00]);
        assert_eq!(civ_freq_hz(&civ_freq(14_074_000)), 14_074_000);
        let c = set_commands(Proto::CiV(0x94), 7_074_000);
        assert_eq!(
            c[0],
            [0xFE, 0xFE, 0x94, 0xE0, 0x05, 0x00, 0x40, 0x07, 0x07, 0x00, 0xFD]
        );
        assert_eq!(
            set_commands(Proto::YaesuText, 7_074_000)[0],
            b"FA007074000;"
        );
        assert_eq!(
            set_commands(Proto::Kenwood, 14_074_000)[0],
            b"FA00014074000;"
        );
        assert_eq!(
            ptt_command(Proto::CiV(0xA4), true),
            [0xFE, 0xFE, 0xA4, 0xE0, 0x1C, 0x00, 0x01, 0xFD]
        );
        assert_eq!(ptt_command(Proto::Yaesu5, false), [0, 0, 0, 0, 0x88]);
        assert_eq!(
            set_commands_in(Proto::Yaesu5, 6_070_000, RigMode::Am)[1],
            [0x04, 0, 0, 0, 0x07]
        );
        assert_eq!(
            set_commands_in(Proto::YaesuText, 6_070_000, RigMode::Am)[1],
            b"MD05;"
        );
        assert_eq!(set_commands_in(Proto::Elecraft, 6_070_000, RigMode::Am).len(), 2);
        assert_eq!(
            set_commands_in(Proto::CiV(0x94), 6_070_000, RigMode::Am)[1],
            [0xFE, 0xFE, 0x94, 0xE0, 0x06, 0x02, 0x01, 0xFD]
        );
        assert_eq!(bands("ft4")[..2], ["80m", "40m"]);
        assert_eq!(bands("ft8").len(), 11);
        assert!(bands("swl").len() > 10);
        for k in ["yaesu5", "yaesu", "kenwood", "elecraft", "civ:94"] {
            assert_eq!(Proto::parse(k).unwrap().key(), k);
        }
        assert_eq!(Proto::parse("civ:a4"), Some(Proto::CiV(0xA4)));
    }

    #[test]
    fn dispatch_calling_frequencies() {
        // signal inside the US data segments (40 m 7.000-7.125, 20 m 14.000-14.150 MHz) and above
        // the FT8 and JS8 passbands (dial + 0..3000 Hz)
        for (b, lo, hi) in [
            ("40m", 7_000_000, 7_125_000),
            ("20m", 14_000_000, 14_150_000),
        ] {
            let d = preset("dispatch", b).unwrap();
            assert!(d + 1000 >= lo && d + 1500 <= hi, "{b}");
            for m in ["ft8", "js8"] {
                assert!(d + 1000 >= preset(m, b).unwrap() + 3000, "{b}: {m}");
            }
        }
        assert_eq!(preset("dispatch", "40m"), Some(7_084_000));
        assert_eq!(preset("dispatch", "20m"), Some(14_084_000));
    }

    /// The whole CAT exchange through a pseudo-terminal pair, the radio played by the test.
    #[cfg(target_os = "linux")]
    #[test]
    fn cat_exchange_over_a_pty() {
        use std::io::{Read, Write};
        use std::os::raw::{c_char, c_int};
        use std::os::unix::io::FromRawFd;
        extern "C" {
            fn posix_openpt(flags: c_int) -> c_int;
            fn grantpt(fd: c_int) -> c_int;
            fn unlockpt(fd: c_int) -> c_int;
            fn ptsname(fd: c_int) -> *const c_char;
        }
        let (mfd, name) = unsafe {
            let m = posix_openpt(0o2 | 0o400); // O_RDWR | O_NOCTTY
            assert!(m >= 0);
            assert_eq!(grantpt(m), 0);
            assert_eq!(unlockpt(m), 0);
            let n = std::ffi::CStr::from_ptr(ptsname(m))
                .to_string_lossy()
                .into_owned();
            (m, n)
        };
        let mut radio = unsafe { std::fs::File::from_raw_fd(mfd) };
        let mut p = Port::open(&name).unwrap();
        p.configure(9600, 2).unwrap(); // termios on the slave side
                                       // the radio side stays open until the reply has been read: closing a pty master
                                       // discards what the slave has not read yet
        let rig = std::thread::spawn(move || {
            let mut got = vec![0u8; 15];
            radio.read_exact(&mut got).unwrap();
            radio.write_all(&[0x01, 0x40, 0x74, 0x00, 0x0a]).unwrap();
            (got, radio)
        });
        let f = tune(&mut p, 14_074_000, Mode::Dig).unwrap();
        let (got, _radio) = rig.join().unwrap();
        assert_eq!(&got[0..5], &cmd_set_freq(14_074_000));
        assert_eq!(&got[5..10], &cmd_set_mode(Mode::Dig));
        assert_eq!(&got[10..15], &CMD_READ);
        assert_eq!(f, 14_074_000);
    }

    /// CI-V over a pty: the radio echoes our command (as the CI-V bus does), then answers.
    #[cfg(target_os = "linux")]
    #[test]
    fn civ_read_skips_the_echo() {
        use std::io::{Read, Write};
        use std::os::raw::{c_char, c_int};
        use std::os::unix::io::FromRawFd;
        extern "C" {
            fn posix_openpt(flags: c_int) -> c_int;
            fn grantpt(fd: c_int) -> c_int;
            fn unlockpt(fd: c_int) -> c_int;
            fn ptsname(fd: c_int) -> *const c_char;
        }
        let (mfd, name) = unsafe {
            let m = posix_openpt(0o2 | 0o400);
            assert!(m >= 0);
            assert_eq!(grantpt(m), 0);
            assert_eq!(unlockpt(m), 0);
            let n = std::ffi::CStr::from_ptr(ptsname(m))
                .to_string_lossy()
                .into_owned();
            (m, n)
        };
        let mut radio = unsafe { std::fs::File::from_raw_fd(mfd) };
        let mut cat = Cat::open(&name, Proto::CiV(0x94), 19200).unwrap();
        let rig = std::thread::spawn(move || {
            let mut q = [0u8; 6];
            radio.read_exact(&mut q).unwrap();
            let mut reply = q.to_vec(); // echo
            reply.extend([0xFE, 0xFE, 0xE0, 0x94, 0x03]);
            reply.extend(civ_freq(14_074_000));
            reply.push(0xFD);
            radio.write_all(&reply).unwrap();
            (q, radio)
        });
        let f = cat.read_freq().unwrap();
        let (q, _radio) = rig.join().unwrap();
        assert_eq!(q, [0xFE, 0xFE, 0x94, 0xE0, 0x03, 0xFD]);
        assert_eq!(f, 14_074_000);
    }
}
