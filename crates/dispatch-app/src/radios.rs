// SPDX-License-Identifier: GPL-3.0-or-later
//! Radio setup: for each supported transceiver, how to connect it (Digirig cable and port, or the
//! radio's own USB), how to key it, its CAT protocol and rate, and the radio settings to make.
//!
//! Menu settings are given by name, with numbers only where they have been checked on the radio
//! (FT-857/897). Defaults for CAT rates and CI-V addresses are the factory values; the radio and
//! the application only need to agree.

use crate::cat::Proto;

/// How to key the transmitter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keying {
    /// The PTT line of the Digirig's audio cable (Digirig Mobile RTS; Digirig Lite GPIO).
    Line,
    /// A CAT command over the serial port.
    Cat,
    /// The radio's VOX.
    Vox,
}

#[derive(Clone, Copy, Debug)]
pub struct Radio {
    pub id: &'static str,
    pub name: &'static str,
    /// None: no CAT (frequency set by hand).
    pub proto: Option<Proto>,
    pub baud: u32,
    pub keying: Keying,
    /// The radio has a built-in USB sound card and CAT port, so a Digirig is optional.
    pub usb: bool,
    /// Connections (Digirig cables and ports, or USB).
    pub connect: &'static str,
    /// Digirig Mobile serial configuration for CAT through its serial socket.
    pub digirig_serial: &'static str,
    /// The mode to operate in.
    pub mode: &'static str,
    /// Radio settings to make, one per line.
    pub settings: &'static [&'static str],
}

const YAESU_DATA: &str = "Digirig audio socket -> radio's 6-pin mini-DIN DATA jack (rear): \
receive audio, transmit audio and the PTT line.";

pub const RADIOS: &[Radio] = &[
    Radio {
        id: "ft817",
        name: "Yaesu FT-817 / FT-818",
        proto: Some(Proto::Yaesu5),
        baud: 4800,
        keying: Keying::Line,
        usb: false,
        connect: "Digirig audio socket -> 6-pin mini-DIN DATA jack (rear). Digirig serial \
                  socket -> 8-pin mini-DIN ACC jack (rear), for CAT.",
        digirig_serial: "logic levels",
        mode: "DIG (DIG MODE: USER-U)",
        settings: &[
            "CAT RATE: 4800 (or set the same rate here)",
            "DIG MODE: USER-U",
            "DIG MIC (data input level): raise until the power you want is reached with the transmit level here at -10 dBFS",
            "Transmit in DIG: in USB the radio takes audio from the microphone, not the DATA jack",
        ],
    },
    Radio {
        id: "ft857",
        name: "Yaesu FT-857 / FT-857D",
        proto: Some(Proto::Yaesu5),
        baud: 4800,
        keying: Keying::Line,
        usb: false,
        connect: "Digirig audio socket -> 6-pin mini-DIN DATA jack (rear). Digirig serial \
                  socket -> 8-pin mini-DIN CAT jack (rear).",
        digirig_serial: "logic levels",
        mode: "DIG (menu 038 DIG MODE: USER-U)",
        settings: &[
            "019 CAT RATE: 4800",
            "037 DIG GAIN: about 35, then set the transmit level here for no ALC",
            "038 DIG MODE: USER-U",
            "040 DIG VOX: only if keying by VOX",
            "Transmit in DIG: in USB the DATA jack audio is ignored",
            "Tuner on the rear CAT jack? Put CAT on the front RJ-45 mic jack instead (menu MIC SEL: CAT)",
            "No CAT cable: audio and PTT still work through the DATA cable; set the dial by hand",
        ],
    },
    Radio {
        id: "ft897",
        name: "Yaesu FT-897 / FT-897D",
        proto: Some(Proto::Yaesu5),
        baud: 4800,
        keying: Keying::Line,
        usb: false,
        connect: "Digirig audio socket -> 6-pin mini-DIN DATA jack (rear). Digirig serial \
                  socket -> 8-pin mini-DIN CAT jack (rear).",
        digirig_serial: "logic levels",
        mode: "DIG (menu 038 DIG MODE: USER-U)",
        settings: &[
            "019 CAT RATE: 4800",
            "037 DIG GAIN: about 35, then set the transmit level here for no ALC",
            "038 DIG MODE: USER-U",
            "040 DIG VOX: only if keying by VOX",
            "Transmit in DIG: in USB the DATA jack audio is ignored",
            "Tuner on the rear CAT jack? Put CAT on the front RJ-45 mic jack instead (menu MIC SEL: CAT)",
            "No CAT cable: audio and PTT still work through the DATA cable; set the dial by hand",
        ],
    },
    Radio {
        id: "ft891",
        name: "Yaesu FT-891",
        proto: Some(Proto::YaesuText),
        baud: 4800,
        keying: Keying::Line,
        usb: false,
        connect: "Digirig audio socket -> 6-pin mini-DIN RTTY/DATA jack (rear). CAT: the \
                  radio's own USB port (its 'Enhanced' serial port), or the Digirig DR-891.",
        digirig_serial: "not used (CAT over the radio's USB)",
        mode: "DATA-U",
        settings: &[
            "CAT RATE: 4800 (or set the same rate here)",
            "Data input from the rear jack (DATA IN SELECT: REAR)",
            "Data PTT from the rear jack (DATA PTT SELECT: DAKY)",
            "Data mode: OTHERS, with DATA-U selected by MODE",
        ],
    },
    Radio {
        id: "ft991",
        name: "Yaesu FT-991 / FT-991A",
        proto: Some(Proto::YaesuText),
        baud: 4800,
        keying: Keying::Cat,
        usb: true,
        connect: "One USB cable to the radio: its sound card ('USB Audio CODEC') and its \
                  Enhanced serial port for CAT. A Digirig on the 6-pin DATA jack also works.",
        digirig_serial: "not used",
        mode: "DATA-U",
        settings: &[
            "CAT RATE: 4800 (or set the same rate here)",
            "Data input: USB (or REAR with a Digirig)",
            "Data PTT: by CAT (RTS/DTR off)",
            "Data mode: OTHERS; select DATA-U",
            "Here: Audio in / out = the radio's USB Audio CODEC",
        ],
    },
    Radio {
        id: "ft710",
        name: "Yaesu FT-710",
        proto: Some(Proto::YaesuText),
        baud: 38400,
        keying: Keying::Cat,
        usb: true,
        connect: "One USB cable to the radio: its sound card and its Enhanced serial port for \
                  CAT.",
        digirig_serial: "not used",
        mode: "DATA-U",
        settings: &[
            "CAT RATE: 38400 (or set the same rate here)",
            "Data input: USB",
            "Select DATA-U",
            "Here: Audio in / out = the radio's USB Audio CODEC",
        ],
    },
    Radio {
        id: "ftdx10",
        name: "Yaesu FTDX10",
        proto: Some(Proto::YaesuText),
        baud: 38400,
        keying: Keying::Cat,
        usb: true,
        connect: "One USB cable to the radio: its sound card and its Enhanced serial port for \
                  CAT.",
        digirig_serial: "not used",
        mode: "DATA-U",
        settings: &[
            "CAT RATE: 38400 (or set the same rate here)",
            "Data input: USB",
            "Select DATA-U",
            "Here: Audio in / out = the radio's USB Audio CODEC",
        ],
    },
    Radio {
        id: "ic7300",
        name: "Icom IC-7300",
        proto: Some(Proto::CiV(0x94)),
        baud: 19200,
        keying: Keying::Cat,
        usb: true,
        connect: "One USB cable to the radio (its sound card and CI-V). With a Digirig: audio \
                  socket -> 13-pin ACC jack, serial socket -> 3.5 mm REMOTE (CI-V) jack.",
        digirig_serial: "CI-V",
        mode: "USB-D (USB with DATA on)",
        settings: &[
            "CI-V Address: 94h",
            "CI-V Baud Rate (USB port: CI-V USB Baud Rate): 19200, or set the same rate here",
            "CI-V Transceive: OFF",
            "DATA MOD: USB (or ACC with a Digirig)",
            "Here: Audio in / out = the radio's USB Audio CODEC",
        ],
    },
    Radio {
        id: "ic705",
        name: "Icom IC-705",
        proto: Some(Proto::CiV(0xA4)),
        baud: 19200,
        keying: Keying::Cat,
        usb: true,
        connect: "One USB cable to the radio (its sound card and CI-V); a Digirig is not \
                  needed.",
        digirig_serial: "not used",
        mode: "USB-D (USB with DATA on)",
        settings: &[
            "CI-V Address: A4h",
            "CI-V USB Baud Rate: 19200, or set the same rate here",
            "CI-V Transceive: OFF",
            "DATA MOD: USB",
            "Here: Audio in / out = the radio's USB Audio CODEC",
        ],
    },
    Radio {
        id: "ic7100",
        name: "Icom IC-7100",
        proto: Some(Proto::CiV(0x88)),
        baud: 19200,
        keying: Keying::Cat,
        usb: true,
        connect: "One USB cable to the radio (its sound card and CI-V).",
        digirig_serial: "CI-V",
        mode: "USB-D (USB with DATA on)",
        settings: &[
            "CI-V Address: 88h",
            "CI-V USB Baud Rate: 19200, or set the same rate here",
            "DATA MOD: USB",
            "Here: Audio in / out = the radio's USB Audio CODEC",
        ],
    },
    Radio {
        id: "ic7610",
        name: "Icom IC-7610",
        proto: Some(Proto::CiV(0x98)),
        baud: 19200,
        keying: Keying::Cat,
        usb: true,
        connect: "One USB cable to the radio (its sound card and CI-V).",
        digirig_serial: "CI-V",
        mode: "USB-D (USB with DATA on)",
        settings: &[
            "CI-V Address: 98h",
            "CI-V USB Baud Rate: 19200, or set the same rate here",
            "DATA MOD: USB",
            "Here: Audio in / out = the radio's USB Audio CODEC",
        ],
    },
    Radio {
        id: "ic7200",
        name: "Icom IC-7200",
        proto: Some(Proto::CiV(0x76)),
        baud: 19200,
        keying: Keying::Cat,
        usb: true,
        connect: "One USB cable to the radio (its sound card and CI-V).",
        digirig_serial: "CI-V",
        mode: "USB-D (USB with DATA on)",
        settings: &[
            "CI-V Address: 76h",
            "CI-V baud rate: 19200, or set the same rate here",
            "DATA MOD: USB",
        ],
    },
    Radio {
        id: "ic718",
        name: "Icom IC-718",
        proto: Some(Proto::CiV(0x5E)),
        baud: 9600,
        keying: Keying::Line,
        usb: false,
        connect: "Digirig audio socket -> 13-pin ACC jack (audio and SEND for PTT). Digirig \
                  serial socket -> 3.5 mm REMOTE (CI-V) jack.",
        digirig_serial: "CI-V",
        mode: "USB",
        settings: &[
            "CI-V Address: 5Eh",
            "CI-V baud rate: 9600, or set the same rate here",
            "No data mode: the ACC input is used while SEND is keyed",
        ],
    },
    Radio {
        id: "ic706",
        name: "Icom IC-706 MkIIG",
        proto: Some(Proto::CiV(0x58)),
        baud: 9600,
        keying: Keying::Line,
        usb: false,
        connect: "Digirig audio socket -> 6-pin mini-DIN DATA jack (rear). Digirig serial \
                  socket -> 3.5 mm REMOTE (CI-V) jack.",
        digirig_serial: "CI-V",
        mode: "USB",
        settings: &["CI-V Address: 58h", "CI-V baud rate: 9600, or set the same rate here"],
    },
    Radio {
        id: "ts480",
        name: "Kenwood TS-480",
        proto: Some(Proto::Kenwood),
        baud: 9600,
        keying: Keying::Line,
        usb: false,
        connect: "Digirig audio socket -> 6-pin mini-DIN DATA jack (rear; the PKS line keys \
                  the radio and selects the data input). Digirig serial socket -> DB9 COM port.",
        digirig_serial: "RS-232",
        mode: "USB",
        settings: &[
            "COM port speed: 9600 (or set the same rate here)",
            "Keying by the DATA jack's PTT line uses the data input automatically",
        ],
    },
    Radio {
        id: "ts590",
        name: "Kenwood TS-590S / TS-590SG",
        proto: Some(Proto::Kenwood),
        baud: 115200,
        keying: Keying::Cat,
        usb: true,
        connect: "One USB cable to the radio (its sound card and virtual COM port).",
        digirig_serial: "RS-232",
        mode: "USB-DATA (DATA on)",
        settings: &[
            "USB COM port speed: 115200 (or set the same rate here)",
            "Audio input for data: USB",
            "Here: Audio in / out = the radio's USB Audio CODEC",
        ],
    },
    Radio {
        id: "ts2000",
        name: "Kenwood TS-2000",
        proto: Some(Proto::Kenwood),
        baud: 9600,
        keying: Keying::Line,
        usb: false,
        connect: "Digirig audio socket -> 13-pin ACC2 jack (audio and PKS). Digirig serial \
                  socket -> DB9 COM port.",
        digirig_serial: "RS-232",
        mode: "USB",
        settings: &["COM port speed: 9600 (or set the same rate here)"],
    },
    Radio {
        id: "kx3",
        name: "Elecraft KX2 / KX3",
        proto: Some(Proto::Elecraft),
        baud: 38400,
        keying: Keying::Cat,
        usb: false,
        connect: "Digirig audio socket -> the radio's PHONES and MIC jacks (Digirig cable). \
                  Digirig serial socket -> ACC1 jack, for CAT.",
        digirig_serial: "RS-232",
        mode: "DATA A",
        settings: &[
            "RS232: 38400 (or set the same rate here)",
            "MODE: DATA, DATA MD: DATA A",
            "MIC BIAS: OFF; MIC gain low; set the transmit level here for no ALC",
        ],
    },
    Radio {
        id: "k3",
        name: "Elecraft K3 / K3S",
        proto: Some(Proto::Elecraft),
        baud: 38400,
        keying: Keying::Cat,
        usb: false,
        connect: "Digirig audio socket -> LINE IN / LINE OUT (rear). Digirig serial socket -> \
                  RS-232 port (or the K3S's USB).",
        digirig_serial: "RS-232",
        mode: "DATA A",
        settings: &[
            "RS232 rate: 38400 (or set the same rate here)",
            "MODE: DATA, DATA MD: DATA A; MIC SEL: LINE IN",
        ],
    },
    Radio {
        id: "trusdx",
        name: "(tr)uSDX",
        proto: Some(Proto::Kenwood),
        baud: 115200,
        keying: Keying::Cat,
        usb: false,
        connect: "Digirig audio socket -> the radio's MIC and SPK jacks (Digirig cable). CAT: \
                  the radio's own USB port (it answers as a Kenwood TS-480).",
        digirig_serial: "not used (CAT over the radio's USB)",
        mode: "USB",
        settings: &[
            "CAT over USB at 115200",
            "Keying by CAT; VOX also works (set rig to VOX here)",
            "Keep the transmit level low: the radio's input is sensitive",
        ],
    },
    Radio {
        id: "tx500",
        name: "Lab599 TX-500",
        proto: Some(Proto::Kenwood),
        baud: 9600,
        keying: Keying::Cat,
        usb: false,
        connect: "Digirig audio and serial sockets -> the radio's Digirig cables (Lab599 \
                  cable set).",
        digirig_serial: "TX-500",
        mode: "DIG (USB)",
        settings: &["CAT rate: 9600 (or set the same rate here)"],
    },
    Radio {
        id: "g90",
        name: "Xiegu G90",
        proto: Some(Proto::CiV(0x70)),
        baud: 19200,
        keying: Keying::Cat,
        usb: false,
        connect: "Through a Xiegu data interface (DE-19 / CE-19): Digirig audio to its audio \
                  jacks, CI-V on its serial port.",
        digirig_serial: "CI-V",
        mode: "USB",
        settings: &[
            "CI-V address: check the radio's menu (often 70h) and set the same here",
            "CI-V rate: 19200 (or set the same rate here)",
        ],
    },
    Radio {
        id: "x6100",
        name: "Xiegu X6100",
        proto: Some(Proto::CiV(0x70)),
        baud: 19200,
        keying: Keying::Cat,
        usb: true,
        connect: "The radio's USB port (CI-V and, with current firmware, its sound card); or a \
                  Digirig on its audio jacks.",
        digirig_serial: "CI-V",
        mode: "USB-D / U-DIG",
        settings: &[
            "CI-V address: check the radio's menu (often 70h) and set the same here",
            "CI-V rate: 19200 (or set the same rate here)",
        ],
    },
    Radio {
        id: "other-line",
        name: "Other radio, Digirig cable with PTT line",
        proto: None,
        baud: 0,
        keying: Keying::Line,
        usb: false,
        connect: YAESU_DATA,
        digirig_serial: "not used",
        mode: "the radio's data / USB mode",
        settings: &["Set the frequency by hand; CAT is not used"],
    },
    Radio {
        id: "other-vox",
        name: "Other radio, VOX",
        proto: None,
        baud: 0,
        keying: Keying::Vox,
        usb: false,
        connect: "Digirig audio to the radio's data or mic and speaker jacks; the radio keys \
                  itself on the transmit audio.",
        digirig_serial: "not used",
        mode: "the radio's data / USB mode",
        settings: &[
            "VOX on (data VOX if the radio has one), short VOX delay",
            "Mute computer sounds on this audio device: VOX would send them",
        ],
    },
];

pub fn find(id: &str) -> Option<&'static Radio> {
    RADIOS.iter().find(|r| r.id == id)
}

impl Radio {
    /// The interface profile to use: "cat", "digirig-mobile", "digirig-lite" or "vox".
    /// `lite`: the operator has a Digirig Lite (no serial port, PTT on its GPIO).
    pub fn rig(&self, lite: bool) -> &'static str {
        match self.keying {
            Keying::Cat if self.proto.is_some() => "cat",
            Keying::Vox => "vox",
            _ if lite => "digirig-lite",
            _ => "digirig-mobile",
        }
    }

    /// The setup instructions as lines of text.
    pub fn instructions(&self) -> Vec<String> {
        let mut v = vec![format!("Connect: {}", self.connect)];
        if self.digirig_serial != "not used" && !self.digirig_serial.starts_with("not used") {
            v.push(format!(
                "Digirig Mobile serial configuration for CAT: {}",
                self.digirig_serial
            ));
        }
        v.push(format!(
            "Keying: {}",
            match self.keying {
                Keying::Line => "the Digirig cable's PTT line (Digirig Mobile: RTS; Lite: GPIO)",
                Keying::Cat => "CAT command over the serial port",
                Keying::Vox => "the radio's VOX",
            }
        ));
        match self.proto {
            Some(p) => v.push(format!(
                "CAT: {} at {} baud",
                match p {
                    Proto::Yaesu5 => "Yaesu (5-byte)".to_string(),
                    Proto::YaesuText => "Yaesu (text)".to_string(),
                    Proto::Kenwood => "Kenwood".to_string(),
                    Proto::Elecraft => "Elecraft".to_string(),
                    Proto::CiV(a) => format!("Icom CI-V, address {a:02X}h"),
                },
                self.baud
            )),
            None => v.push("CAT: none (set the dial by hand)".into()),
        }
        v.push(format!("Mode: {}", self.mode));
        for s in self.settings {
            v.push(format!("- {s}"));
        }
        if self.usb {
            v.push("This radio has its own USB sound card and CAT: a Digirig is optional.".into());
        }
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_is_consistent() {
        let mut ids: Vec<&str> = RADIOS.iter().map(|r| r.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), RADIOS.len(), "ids unique");
        for r in RADIOS {
            if let Some(p) = r.proto {
                assert!(
                    [4800, 9600, 19200, 38400, 57600, 115200].contains(&r.baud),
                    "{}",
                    r.id
                );
                assert_eq!(Proto::parse(&p.key()), Some(p));
            }
            assert!(!(r.keying == Keying::Cat && r.proto.is_none()), "{}", r.id);
            assert!(!r.instructions().is_empty());
        }
        assert_eq!(find("ft897").unwrap().rig(false), "digirig-mobile");
        assert_eq!(find("ic7300").unwrap().rig(false), "cat");
        assert_eq!(find("trusdx").unwrap().proto, Some(Proto::Kenwood));
    }
}
