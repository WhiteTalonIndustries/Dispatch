// SPDX-License-Identifier: GPL-3.0-or-later
//! Push-to-talk without third-party crates: serial control lines through the operating system
//! (Digirig Mobile: RTS on its CP2102) and the CM108 codec's GPIO through USB HID (Digirig Lite:
//! GPIO3). Also a Ctrl-C hook so the transmitter is never left keyed.
//!
//! | Profile | Audio | PTT |
//! |---|---|---|
//! | `digirig-mobile` | CM108 USB audio | RTS on the CP2102 serial port |
//! | `digirig-lite` | CM108 USB audio | CM108 GPIO3 (HID output report, as Direwolf and Hamlib) |
//! | `vox` | any 48 kHz card | none (radio VOX) |

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Radio interface profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rig {
    DigirigMobile,
    DigirigLite,
    Vox,
    /// PTT by CAT command (`Ptt::open_cat`).
    Cat,
}

impl Rig {
    pub fn parse(s: &str) -> Result<Rig, String> {
        Ok(match s {
            "digirig-mobile" | "mobile" => Rig::DigirigMobile,
            "digirig-lite" | "lite" => Rig::DigirigLite,
            "vox" | "none" => Rig::Vox,
            "cat" => Rig::Cat,
            _ => {
                return Err(format!(
                    "unknown rig {s}: digirig-mobile, digirig-lite, cat or vox"
                ))
            }
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Rig::DigirigMobile => "digirig-mobile",
            Rig::DigirigLite => "digirig-lite",
            Rig::Vox => "vox",
            Rig::Cat => "cat",
        }
    }
}

/// Serial control line used for PTT.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Line {
    Rts,
    Dtr,
}

pub enum Ptt {
    None,
    Serial(serial::Port, Line),
    Cm108(cm108::Device, u8), // GPIO number (Digirig Lite: 3)
    Cat(crate::cat::Cat),
}

impl Ptt {
    /// Open PTT for a profile. `port` overrides the serial port of the Mobile.
    pub fn open(rig: Rig, port: Option<&str>, line: Line) -> Result<Ptt, String> {
        match rig {
            Rig::Vox => Ok(Ptt::None),
            Rig::Cat => Err("PTT by CAT needs the radio's CAT protocol (choose the radio)".into()),
            Rig::DigirigMobile => {
                let p = match port {
                    Some(p) => p.to_string(),
                    None => serial::guess_port()?,
                };
                let mut s = serial::Port::open(&p)?;
                s.set(Line::Rts, false)?;
                s.set(Line::Dtr, false)?;
                eprintln!("PTT: {p} {line:?}");
                Ok(Ptt::Serial(s, line))
            }
            Rig::DigirigLite => {
                let mut d = cm108::Device::open()?;
                d.gpio(3, false)?;
                eprintln!("PTT: CM108 GPIO3 ({})", d.describe());
                Ok(Ptt::Cm108(d, 3))
            }
        }
    }

    pub fn set(&mut self, on: bool) -> Result<(), String> {
        match self {
            Ptt::None => Ok(()),
            Ptt::Serial(p, l) => p.set(*l, on),
            Ptt::Cm108(d, g) => d.gpio(*g, on),
            Ptt::Cat(c) => c.ptt(on),
        }
    }

    /// PTT by CAT command on `port` (default: the one USB serial port).
    pub fn open_cat(
        port: Option<&str>,
        proto: crate::cat::Proto,
        baud: u32,
    ) -> Result<Ptt, String> {
        let p = match port {
            Some(p) => p.to_string(),
            None => serial::guess_port()?,
        };
        let mut c = crate::cat::Cat::open(&p, proto, baud)?;
        c.ptt(false)?;
        eprintln!("PTT: CAT {} on {p} at {baud}", proto.key());
        Ok(Ptt::Cat(c))
    }

    /// Best guess at the profile from the hardware present: a USB serial port means a Mobile.
    pub fn detect() -> Rig {
        if serial::guess_port().is_ok() {
            Rig::DigirigMobile
        } else if cm108::Device::open().is_ok() {
            Rig::DigirigLite
        } else {
            Rig::Vox
        }
    }
}

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// On Ctrl-C (or SIGTERM), release PTT and exit with status 130.
pub fn release_on_interrupt(ptt: Arc<Mutex<Ptt>>) {
    signals::install();
    std::thread::spawn(move || loop {
        if INTERRUPTED.load(Ordering::SeqCst) {
            if let Ok(mut p) = ptt.lock() {
                let _ = p.set(false);
            }
            eprintln!("\nstopped (PTT released)");
            std::process::exit(130);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    });
}

#[cfg(unix)]
mod signals {
    use super::INTERRUPTED;
    use std::os::raw::c_int;
    extern "C" {
        fn signal(sig: c_int, handler: usize) -> usize;
    }
    extern "C" fn on_signal(_: c_int) {
        INTERRUPTED.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    pub fn install() {
        let h = on_signal as extern "C" fn(c_int) as usize;
        unsafe {
            signal(2, h); // SIGINT
            signal(15, h); // SIGTERM
        }
    }
}

#[cfg(windows)]
mod signals {
    use super::INTERRUPTED;
    #[link(name = "kernel32")]
    extern "system" {
        fn SetConsoleCtrlHandler(handler: Option<extern "system" fn(u32) -> i32>, add: i32) -> i32;
    }
    extern "system" fn on_ctrl(_: u32) -> i32 {
        INTERRUPTED.store(true, std::sync::atomic::Ordering::SeqCst);
        1
    }
    pub fn install() {
        unsafe {
            SetConsoleCtrlHandler(Some(on_ctrl), 1);
        }
    }
}

/// Serial control lines (RTS, DTR) through the operating system.
pub mod serial {
    use super::Line;
    use std::fs::File;

    pub struct Port {
        f: File,
        name: String,
    }

    /// Serial ports a Digirig Mobile (CP2102) or a radio's own USB could be on.
    pub fn candidates() -> Vec<String> {
        #[cfg(windows)]
        {
            // the registry lists every COM port; if it can't be read, try COM1-COM32
            match registry_ports() {
                Some(v) => v.into_iter().map(|(com, _)| com).collect(),
                None => (1..=32)
                    .map(|n| format!("COM{n}"))
                    .filter(|p| Port::open(p).is_ok())
                    .collect(),
            }
        }
        #[cfg(not(windows))]
        {
            let mut v: Vec<String> = std::fs::read_dir("/dev")
                .map(|d| {
                    d.filter_map(|e| e.ok())
                        .map(|e| e.file_name().to_string_lossy().into_owned())
                        .filter(|n| {
                            n.starts_with("cu.usbserial")
                                || n.starts_with("cu.SLAB_USBtoUART")
                                || n.starts_with("cu.usbmodem")
                                || n.starts_with("cu.wchusbserial")
                                || n.starts_with("ttyUSB")
                                || n.starts_with("ttyACM")
                        })
                        .map(|n| format!("/dev/{n}"))
                        .collect()
                })
                .unwrap_or_default();
            v.sort();
            v
        }
    }

    /// Digirig-style USB serial chips (CP210x, FTDI) rather than USB-modem
    /// devices (radios with built-in USB, mesh nodes, microcontrollers).
    pub fn is_usb_uart(port: &str) -> bool {
        let n = port.rsplit('/').next().unwrap_or(port);
        n.starts_with("cu.usbserial") || n.starts_with("cu.SLAB_USBtoUART") || n.starts_with("ttyUSB")
    }

    /// The port to use when none is set: a lone USB serial chip (a Digirig) wins
    /// over USB-modem devices such as mesh radios or a truSDX.
    pub fn pick(c: &[String]) -> Result<String, String> {
        let uart: Vec<&String> = c.iter().filter(|p| is_usb_uart(p)).collect();
        if uart.len() == 1 {
            return Ok(uart[0].clone());
        }
        match c.len() {
            1 => Ok(c[0].clone()),
            0 => Err("no USB serial port found (Digirig Mobile); set the PTT port, or use the Digirig Lite or VOX keying".into()),
            _ => Err(format!(
                "several serial ports ({}); set the PTT port (--ptt PORT)",
                c.join(", ")
            )),
        }
    }

    pub fn guess_port() -> Result<String, String> {
        // Windows names ports COMn whatever they are: the registry's device name tells a
        // CP210x (Silabser, a Digirig) from the rest
        #[cfg(windows)]
        if let Some(v) = registry_ports() {
            let cp: Vec<&(String, String)> = v
                .iter()
                .filter(|(_, dev)| dev.to_ascii_lowercase().contains("silabser"))
                .collect();
            if cp.len() == 1 {
                return Ok(cp[0].0.clone());
            }
        }
        pick(&candidates())
    }

    /// Windows: the COM ports in HKLM\HARDWARE\DEVICEMAP\SERIALCOMM as (COMn, device), for
    /// example ("COM3", "\\Device\\Silabser0"), in COM-number order. `None` if the key
    /// can't be read (no serial ports at all also leaves it absent).
    #[cfg(windows)]
    pub fn registry_ports() -> Option<Vec<(String, String)>> {
        #[link(name = "advapi32")]
        extern "system" {
            fn RegOpenKeyExW(key: isize, sub: *const u16, opts: u32, sam: u32, out: *mut isize)
                -> i32;
            #[allow(clippy::too_many_arguments)]
            fn RegEnumValueW(
                key: isize,
                index: u32,
                name: *mut u16,
                name_len: *mut u32,
                reserved: *mut u32,
                kind: *mut u32,
                data: *mut u8,
                data_len: *mut u32,
            ) -> i32;
            fn RegCloseKey(key: isize) -> i32;
        }
        // HKEY_LOCAL_MACHINE is (HKEY)(LONG)0x80000002, sign-extended
        const HKLM: isize = 0x8000_0002u32 as i32 as isize;
        const KEY_READ: u32 = 0x2_0019;
        const REG_SZ: u32 = 1;
        let sub: Vec<u16> = "HARDWARE\\DEVICEMAP\\SERIALCOMM"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut key: isize = 0;
        if unsafe { RegOpenKeyExW(HKLM, sub.as_ptr(), 0, KEY_READ, &mut key) } != 0 {
            return None;
        }
        let text = |w: &[u16]| {
            let n = w.iter().position(|&c| c == 0).unwrap_or(w.len());
            String::from_utf16_lossy(&w[..n])
        };
        let mut out = Vec::new();
        for index in 0..256u32 {
            let mut name = [0u16; 256];
            let mut name_len = name.len() as u32;
            let mut data = [0u16; 64];
            let mut data_len = (data.len() * 2) as u32;
            let mut kind = 0u32;
            let r = unsafe {
                RegEnumValueW(
                    key,
                    index,
                    name.as_mut_ptr(),
                    &mut name_len,
                    std::ptr::null_mut(),
                    &mut kind,
                    data.as_mut_ptr() as *mut u8,
                    &mut data_len,
                )
            };
            if r != 0 {
                break; // ERROR_NO_MORE_ITEMS, or a value too long to be a port
            }
            if kind == REG_SZ {
                let com = text(&data[..(data_len as usize / 2).min(data.len())]);
                if !com.is_empty() {
                    out.push((com, text(&name[..(name_len as usize).min(name.len())])));
                }
            }
        }
        unsafe { RegCloseKey(key) };
        out.sort_by_key(|(com, _)| com.trim_start_matches("COM").parse::<u32>().unwrap_or(u32::MAX));
        Some(out)
    }

    #[cfg(unix)]
    mod sys {
        use std::os::raw::{c_int, c_ulong};
        extern "C" {
            pub fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
        }
        #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
        pub const TIOCMBIS: c_ulong = 0x8004_746c;
        #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
        pub const TIOCMBIC: c_ulong = 0x8004_746b;
        #[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "freebsd")))]
        pub const TIOCMBIS: c_ulong = 0x5416;
        #[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "freebsd")))]
        pub const TIOCMBIC: c_ulong = 0x5417;
        pub const TIOCM_DTR: c_int = 0x002;
        pub const TIOCM_RTS: c_int = 0x004;
        #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
        pub const O_NOCTTY: i32 = 0x20000;
        #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
        pub const O_NONBLOCK: i32 = 0x4;
        #[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "freebsd")))]
        pub const O_NOCTTY: i32 = 0o400;
        #[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "freebsd")))]
        pub const O_NONBLOCK: i32 = 0o4000;

        use std::os::raw::c_void;
        extern "C" {
            pub fn tcgetattr(fd: c_int, t: *mut c_void) -> c_int;
            pub fn tcsetattr(fd: c_int, act: c_int, t: *const c_void) -> c_int;
            pub fn cfmakeraw(t: *mut c_void);
            pub fn cfsetspeed(t: *mut c_void, speed: c_ulong) -> c_int;
        }

        // struct termios: macOS/BSD has 8-byte tcflag_t (c_cflag at byte 16) and speed_t equal to
        // the baud rate; Linux has 4-byte tcflag_t (c_cflag at byte 8) and Bnnn codes.
        #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
        mod layout {
            pub const CSTOPB: u64 = 0x400;
            pub const CREAD: u64 = 0x800;
            pub const CLOCAL: u64 = 0x8000;
            /// CCTS_OFLOW | CRTS_IFLOW | CDTR_IFLOW | CDSR_OFLOW | CCAR_OFLOW
            pub const FLOW: u64 = 0x001f_0000;
            pub unsafe fn set_cflag(t: *mut std::os::raw::c_void, bits: u64, on: bool) {
                let p = (t as *mut u8).add(16) as *mut u64;
                *p = if on { *p | bits } else { *p & !bits };
            }
            pub fn speed(baud: u32) -> Option<std::os::raw::c_ulong> {
                [4800, 9600, 19200, 38400, 57600, 115200]
                    .contains(&baud)
                    .then_some(baud as _)
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "freebsd")))]
        mod layout {
            pub const CSTOPB: u64 = 0o100;
            pub const CREAD: u64 = 0o200;
            pub const CLOCAL: u64 = 0o4000;
            /// CRTSCTS
            pub const FLOW: u64 = 0o20000000000;
            pub unsafe fn set_cflag(t: *mut std::os::raw::c_void, bits: u64, on: bool) {
                let p = (t as *mut u8).add(8) as *mut u32;
                *p = if on {
                    *p | bits as u32
                } else {
                    *p & !(bits as u32)
                };
            }
            pub fn speed(baud: u32) -> Option<std::os::raw::c_ulong> {
                Some(match baud {
                    4800 => 0o14,
                    9600 => 0o15,
                    19200 => 0o16,
                    38400 => 0o17,
                    57600 => 0o10001,
                    115200 => 0o10002,
                    _ => return None,
                })
            }
        }
        pub use layout::*;
    }

    #[cfg(windows)]
    mod sys {
        use std::os::raw::c_void;
        #[link(name = "kernel32")]
        extern "system" {
            pub fn EscapeCommFunction(h: *mut c_void, func: u32) -> i32;
            pub fn GetCommState(h: *mut c_void, dcb: *mut Dcb) -> i32;
            pub fn SetCommState(h: *mut c_void, dcb: *const Dcb) -> i32;
            pub fn SetCommTimeouts(h: *mut c_void, t: *const CommTimeouts) -> i32;
        }
        /// Win32 DCB (28 bytes); the bit fields are packed into `flags`.
        #[repr(C)]
        #[derive(Default)]
        pub struct Dcb {
            pub dcb_length: u32,
            pub baud_rate: u32,
            pub flags: u32,
            pub w_reserved: u16,
            pub xon_lim: u16,
            pub xoff_lim: u16,
            pub byte_size: u8,
            pub parity: u8,
            pub stop_bits: u8,
            pub xon_char: i8,
            pub xoff_char: i8,
            pub error_char: i8,
            pub eof_char: i8,
            pub evt_char: i8,
            pub w_reserved1: u16,
        }
        #[repr(C)]
        pub struct CommTimeouts {
            pub read_interval: u32,
            pub read_total_multiplier: u32,
            pub read_total_constant: u32,
            pub write_total_multiplier: u32,
            pub write_total_constant: u32,
        }
        pub const SETRTS: u32 = 3;
        pub const CLRRTS: u32 = 4;
        pub const SETDTR: u32 = 5;
        pub const CLRDTR: u32 = 6;
    }

    impl Port {
        pub fn open(name: &str) -> Result<Port, String> {
            let mut o = std::fs::OpenOptions::new();
            o.read(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                o.custom_flags(sys::O_NOCTTY | sys::O_NONBLOCK);
            }
            #[cfg(windows)]
            {
                // a COM port is opened for exclusive use
                use std::os::windows::fs::OpenOptionsExt;
                o.share_mode(0);
            }
            #[cfg(windows)]
            let path = format!(r"\\.\{name}");
            #[cfg(not(windows))]
            let path = name.to_string();
            let f = o
                .open(&path)
                .map_err(|e| format!("cannot open {name}: {e}"))?;
            Ok(Port {
                f,
                name: name.into(),
            })
        }

        pub fn name(&self) -> &str {
            &self.name
        }

        pub fn write_all(&mut self, b: &[u8]) -> Result<(), String> {
            use std::io::Write;
            let t = std::time::Instant::now();
            let mut done = 0;
            while done < b.len() {
                match self.f.write(&b[done..]) {
                    Ok(n) => done += n,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(e) => return Err(format!("{}: write failed: {e}", self.name)),
                }
                if t.elapsed().as_millis() > 1000 {
                    return Err(format!("{}: write timed out", self.name));
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            Ok(())
        }

        /// Read exactly `n` bytes, waiting up to `timeout_ms`.
        pub fn read_exact(&mut self, n: usize, timeout_ms: u64) -> Result<Vec<u8>, String> {
            use std::io::Read;
            let t = std::time::Instant::now();
            let mut out = Vec::with_capacity(n);
            let mut buf = [0u8; 64];
            while out.len() < n {
                match self.f.read(&mut buf[..n - out.len()]) {
                    Ok(k) => out.extend_from_slice(&buf[..k]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(e) => return Err(format!("{}: read failed: {e}", self.name)),
                }
                if out.len() < n {
                    if t.elapsed().as_millis() as u64 > timeout_ms {
                        return Err(if out.is_empty() {
                            format!(
                                "{}: no reply from the radio (check its CAT rate and the cable)",
                                self.name
                            )
                        } else {
                            format!("{}: partial reply {:02x?}", self.name, out)
                        });
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
            Ok(out)
        }

        /// Discard anything waiting to be read.
        pub fn drain(&mut self) {
            use std::io::Read;
            let mut buf = [0u8; 64];
            while matches!(self.f.read(&mut buf), Ok(k) if k > 0) {}
        }

        /// Raw 8-bit, no parity, `stop_bits` (1 or 2), at `baud`.
        #[cfg(unix)]
        pub fn configure(&mut self, baud: u32, stop_bits: u8) -> Result<(), String> {
            use std::os::unix::io::AsRawFd;
            let fd = self.f.as_raw_fd();
            // termios is handled through libc's own functions; only c_cflag's offset and flag
            // values are needed directly, and those are fixed per system
            let mut t = [0u64; 32];
            let tp = t.as_mut_ptr() as *mut std::os::raw::c_void;
            let speed = sys::speed(baud).ok_or(format!("unsupported baud rate {baud}"))?;
            unsafe {
                if sys::tcgetattr(fd, tp) != 0 {
                    return Err(format!(
                        "{}: not a serial port: {}",
                        self.name,
                        std::io::Error::last_os_error()
                    ));
                }
                sys::cfmakeraw(tp);
                if sys::cfsetspeed(tp, speed) != 0 {
                    return Err(format!("{}: cannot set {baud} baud", self.name));
                }
                sys::set_cflag(tp, sys::CLOCAL | sys::CREAD, true);
                // no hardware flow control: with it, the driver holds output until CTS, and
                // writes appear to succeed while nothing reaches the radio
                sys::set_cflag(tp, sys::FLOW, false);
                sys::set_cflag(tp, sys::CSTOPB, stop_bits == 2);
                if sys::tcsetattr(fd, 0, tp) != 0 {
                    return Err(format!(
                        "{}: tcsetattr failed: {}",
                        self.name,
                        std::io::Error::last_os_error()
                    ));
                }
            }
            Ok(())
        }

        /// Set the line for CAT: `baud`, 8 data bits, no parity, `stop_bits`, no handshaking,
        /// RTS and DTR left to [`Port::set`]; reads return at once with what has arrived.
        #[cfg(windows)]
        pub fn configure(&mut self, baud: u32, stop_bits: u8) -> Result<(), String> {
            use std::os::windows::io::AsRawHandle;
            let h = self.f.as_raw_handle() as *mut std::os::raw::c_void;
            let mut d = sys::Dcb {
                dcb_length: std::mem::size_of::<sys::Dcb>() as u32,
                ..Default::default()
            };
            if unsafe { sys::GetCommState(h, &mut d) } == 0 {
                return Err(format!(
                    "{}: GetCommState failed: {}",
                    self.name,
                    std::io::Error::last_os_error()
                ));
            }
            d.dcb_length = std::mem::size_of::<sys::Dcb>() as u32;
            d.baud_rate = baud;
            d.byte_size = 8;
            d.parity = 0; // NOPARITY
            d.stop_bits = if stop_bits >= 2 { 2 } else { 0 }; // TWOSTOPBITS, ONESTOPBIT
            // fBinary on; parity check, CTS/DSR flow, DSR sensitivity, XON/XOFF, error
            // replacement, null stripping and abort-on-error off; DTR and RTS control
            // "disable" (held low until set explicitly)
            let off: u32 = (1 << 1)
                | (1 << 2)
                | (1 << 3)
                | (0b11 << 4)
                | (1 << 6)
                | (1 << 8)
                | (1 << 9)
                | (1 << 10)
                | (1 << 11)
                | (0b11 << 12)
                | (1 << 14);
            d.flags = (d.flags & !off) | 1;
            if unsafe { sys::SetCommState(h, &d) } == 0 {
                return Err(format!(
                    "{}: cannot set {baud} baud: {}",
                    self.name,
                    std::io::Error::last_os_error()
                ));
            }
            // ReadIntervalTimeout MAXDWORD with zero totals: a read returns immediately
            let t = sys::CommTimeouts {
                read_interval: u32::MAX,
                read_total_multiplier: 0,
                read_total_constant: 0,
                write_total_multiplier: 0,
                write_total_constant: 1000,
            };
            if unsafe { sys::SetCommTimeouts(h, &t) } == 0 {
                return Err(format!(
                    "{}: SetCommTimeouts failed: {}",
                    self.name,
                    std::io::Error::last_os_error()
                ));
            }
            Ok(())
        }

        /// Assert or release one control line.
        pub fn set(&mut self, line: Line, on: bool) -> Result<(), String> {
            #[cfg(unix)]
            {
                use std::os::unix::io::AsRawFd;
                let bit: std::os::raw::c_int = match line {
                    Line::Rts => sys::TIOCM_RTS,
                    Line::Dtr => sys::TIOCM_DTR,
                };
                let req = if on { sys::TIOCMBIS } else { sys::TIOCMBIC };
                let r = unsafe {
                    sys::ioctl(self.f.as_raw_fd(), req, &bit as *const std::os::raw::c_int)
                };
                if r != 0 {
                    return Err(format!(
                        "cannot set {line:?} on {}: {}",
                        self.name,
                        std::io::Error::last_os_error()
                    ));
                }
                Ok(())
            }
            #[cfg(windows)]
            {
                use std::os::windows::io::AsRawHandle;
                let f = match (line, on) {
                    (Line::Rts, true) => sys::SETRTS,
                    (Line::Rts, false) => sys::CLRRTS,
                    (Line::Dtr, true) => sys::SETDTR,
                    (Line::Dtr, false) => sys::CLRDTR,
                };
                if unsafe { sys::EscapeCommFunction(self.f.as_raw_handle() as *mut _, f) } == 0 {
                    return Err(format!(
                        "cannot set {line:?} on {}: {}",
                        self.name,
                        std::io::Error::last_os_error()
                    ));
                }
                Ok(())
            }
        }
    }
}

/// CM108 GPIO through USB HID: a 4-byte output report [0, mask, data, 0] with report ID 0
/// (on Linux hidraw the report ID is written first, so 5 bytes), as in Direwolf and Hamlib.
pub mod cm108 {
    pub const VENDOR: u16 = 0x0d8c; // C-Media

    #[cfg(any(target_os = "linux", target_os = "macos", check_macos, test))]
    fn report(gpio: u8, on: bool) -> [u8; 4] {
        let m = 1u8 << (gpio - 1);
        [0, m, if on { m } else { 0 }, 0]
    }

    #[cfg(all(target_os = "linux", not(check_macos)))]
    pub struct Device {
        f: std::fs::File,
        path: String,
    }

    #[cfg(all(target_os = "linux", not(check_macos)))]
    impl Device {
        /// The first /dev/hidraw* whose USB vendor is C-Media.
        pub fn open() -> Result<Device, String> {
            let mut found = Vec::new();
            if let Ok(d) = std::fs::read_dir("/sys/class/hidraw") {
                for e in d.flatten() {
                    let ue =
                        std::fs::read_to_string(e.path().join("device/uevent")).unwrap_or_default();
                    if ue
                        .lines()
                        .any(|l| l.to_uppercase().starts_with("HID_ID=0003:00000D8C:"))
                    {
                        found.push(format!("/dev/{}", e.file_name().to_string_lossy()));
                    }
                }
            }
            found.sort();
            let path = found
                .into_iter()
                .next()
                .ok_or("no CM108 (C-Media) HID device found for Digirig Lite PTT".to_string())?;
            let f = std::fs::OpenOptions::new().write(true).open(&path).map_err(|e| {
                format!("cannot open {path}: {e} (add a udev rule giving the audio group access to C-Media hidraw)")
            })?;
            Ok(Device { f, path })
        }
        pub fn describe(&self) -> String {
            self.path.clone()
        }
        pub fn gpio(&mut self, gpio: u8, on: bool) -> Result<(), String> {
            use std::io::Write;
            let r = report(gpio, on);
            let buf = [0u8, r[0], r[1], r[2], r[3]];
            self.f
                .write_all(&buf)
                .map_err(|e| format!("CM108 GPIO write failed: {e}"))
        }
    }

    #[cfg(any(target_os = "macos", check_macos))]
    pub use super::iokit::Device;

    #[cfg(not(any(target_os = "linux", target_os = "macos", check_macos)))]
    pub struct Device;

    #[cfg(not(any(target_os = "linux", target_os = "macos", check_macos)))]
    impl Device {
        pub fn open() -> Result<Device, String> {
            Err(
                "Digirig Lite (CM108 GPIO) PTT is not yet supported on this system; use --rig vox"
                    .into(),
            )
        }
        pub fn describe(&self) -> String {
            String::new()
        }
        pub fn gpio(&mut self, _: u8, _: bool) -> Result<(), String> {
            Ok(())
        }
    }

    #[cfg(any(target_os = "macos", check_macos))]
    pub(crate) fn report_bytes(gpio: u8, on: bool) -> [u8; 4] {
        report(gpio, on)
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn gpio3_report() {
            assert_eq!(super::report(3, true), [0, 4, 4, 0]);
            assert_eq!(super::report(3, false), [0, 4, 0, 0]);
        }
    }
}

/// macOS: the CM108's HID interface through IOKit.
#[cfg(any(target_os = "macos", check_macos))]
mod iokit {
    use std::os::raw::{c_char, c_void};
    type CFTypeRef = *const c_void;
    type CFIndex = isize;

    #[cfg_attr(target_os = "macos", link(name = "IOKit", kind = "framework"))]
    #[cfg_attr(target_os = "macos", link(name = "CoreFoundation", kind = "framework"))]
    extern "C" {
        static kCFTypeDictionaryKeyCallBacks: [usize; 6];
        static kCFTypeDictionaryValueCallBacks: [usize; 5];
        fn CFDictionaryCreateMutable(
            a: CFTypeRef,
            cap: CFIndex,
            k: *const c_void,
            v: *const c_void,
        ) -> CFTypeRef;
        fn CFDictionarySetValue(d: CFTypeRef, key: CFTypeRef, value: CFTypeRef);
        fn CFNumberCreate(a: CFTypeRef, kind: CFIndex, value: *const c_void) -> CFTypeRef;
        fn CFStringCreateWithCString(a: CFTypeRef, s: *const c_char, encoding: u32) -> CFTypeRef;
        fn CFSetGetCount(s: CFTypeRef) -> CFIndex;
        fn CFSetGetValues(s: CFTypeRef, values: *mut CFTypeRef);
        fn CFRelease(x: CFTypeRef);
        fn CFRetain(x: CFTypeRef) -> CFTypeRef;
        fn IOHIDManagerCreate(a: CFTypeRef, options: u32) -> CFTypeRef;
        fn IOHIDManagerSetDeviceMatching(m: CFTypeRef, matching: CFTypeRef);
        fn IOHIDManagerOpen(m: CFTypeRef, options: u32) -> i32;
        fn IOHIDManagerCopyDevices(m: CFTypeRef) -> CFTypeRef;
        fn IOHIDDeviceOpen(d: CFTypeRef, options: u32) -> i32;
        fn IOHIDDeviceSetReport(
            d: CFTypeRef,
            kind: u32,
            id: CFIndex,
            report: *const u8,
            len: CFIndex,
        ) -> i32;
    }

    const K_CFNUMBER_SINT32: CFIndex = 3;
    const K_CFSTRING_UTF8: u32 = 0x0800_0100;
    const K_IOHID_REPORT_OUTPUT: u32 = 1;

    pub struct Device {
        dev: CFTypeRef,
        manager: CFTypeRef,
    }

    // The IOHIDDevice is only used under the station's PTT mutex.
    unsafe impl Send for Device {}

    impl Device {
        pub fn open() -> Result<Device, String> {
            unsafe {
                let m = IOHIDManagerCreate(std::ptr::null(), 0);
                if m.is_null() {
                    return Err("IOHIDManagerCreate failed".into());
                }
                let dict = CFDictionaryCreateMutable(
                    std::ptr::null(),
                    0,
                    &kCFTypeDictionaryKeyCallBacks as *const _ as *const c_void,
                    &kCFTypeDictionaryValueCallBacks as *const _ as *const c_void,
                );
                let key = CFStringCreateWithCString(
                    std::ptr::null(),
                    c"VendorID".as_ptr(),
                    K_CFSTRING_UTF8,
                );
                let vid: i32 = super::cm108::VENDOR as i32;
                let num = CFNumberCreate(
                    std::ptr::null(),
                    K_CFNUMBER_SINT32,
                    &vid as *const i32 as *const c_void,
                );
                CFDictionarySetValue(dict, key, num);
                CFRelease(key);
                CFRelease(num);
                IOHIDManagerSetDeviceMatching(m, dict);
                CFRelease(dict);
                IOHIDManagerOpen(m, 0);
                let set = IOHIDManagerCopyDevices(m);
                if set.is_null() || CFSetGetCount(set) == 0 {
                    if !set.is_null() {
                        CFRelease(set);
                    }
                    CFRelease(m);
                    return Err("no CM108 (C-Media) HID device found for Digirig Lite PTT".into());
                }
                let n = CFSetGetCount(set) as usize;
                let mut devs: Vec<CFTypeRef> = vec![std::ptr::null(); n];
                CFSetGetValues(set, devs.as_mut_ptr());
                let dev = CFRetain(devs[0]);
                CFRelease(set);
                let r = IOHIDDeviceOpen(dev, 0);
                if r != 0 {
                    CFRelease(dev);
                    CFRelease(m);
                    return Err(format!(
                        "cannot open the CM108 HID device (IOReturn {r:#x})"
                    ));
                }
                Ok(Device { dev, manager: m })
            }
        }

        pub fn describe(&self) -> String {
            "C-Media USB HID".into()
        }

        pub fn gpio(&mut self, gpio: u8, on: bool) -> Result<(), String> {
            let r = super::cm108::report_bytes(gpio, on);
            let e = unsafe {
                IOHIDDeviceSetReport(
                    self.dev,
                    K_IOHID_REPORT_OUTPUT,
                    0,
                    r.as_ptr(),
                    r.len() as CFIndex,
                )
            };
            if e != 0 {
                return Err(format!("CM108 GPIO report failed (IOReturn {e:#x})"));
            }
            Ok(())
        }
    }

    impl Drop for Device {
        fn drop(&mut self) {
            unsafe {
                CFRelease(self.dev);
                CFRelease(self.manager);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_parse() {
        assert_eq!(Rig::parse("digirig-mobile").unwrap(), Rig::DigirigMobile);
        assert_eq!(Rig::parse("lite").unwrap(), Rig::DigirigLite);
        assert_eq!(Rig::parse("vox").unwrap(), Rig::Vox);
        assert!(Rig::parse("digirig-mini").is_err());
        assert!(matches!(
            Ptt::open(Rig::Vox, None, Line::Rts),
            Ok(Ptt::None)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn serial_control_line_reaches_the_os() {
        // /dev/null is not a serial port: the ioctl must be made and its failure reported.
        let mut p = serial::Port::open("/dev/null").unwrap();
        let e = p.set(Line::Rts, true).unwrap_err();
        assert!(e.contains("cannot set Rts on /dev/null"), "{e}");
        assert!(serial::Port::open("/dev/does-not-exist").is_err());
    }
}

#[cfg(test)]
mod pick_tests {
    use super::serial::pick;
    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }
    #[test]
    fn digirig_wins_over_usb_modems() {
        let c = v(&["/dev/cu.usbmodem3", "/dev/cu.usbmodemSN234567892", "/dev/cu.usbserial-314310"]);
        assert_eq!(pick(&c).unwrap(), "/dev/cu.usbserial-314310");
        assert_eq!(pick(&v(&["/dev/ttyACM0"])).unwrap(), "/dev/ttyACM0");
        assert!(pick(&v(&["/dev/ttyUSB0", "/dev/ttyUSB1"])).is_err());
        assert!(pick(&v(&["/dev/ttyACM0", "/dev/ttyACM1"])).is_err());
        assert!(pick(&[]).is_err());
    }
}
