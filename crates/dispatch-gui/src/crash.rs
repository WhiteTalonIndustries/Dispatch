// SPDX-License-Identifier: GPL-3.0-or-later
//! Making failures visible. A Windows release build has no console, so a panic or a fault
//! would otherwise end the program without a word: each one is appended to
//! `~/.dispatch/crash.log` and, on Windows, shown in a message box.
//!
//! Copyright (C) 2026 Robert Larson (KQ4TGD). GNU General Public License, version 3 or later.

use std::io::Write;
use std::path::PathBuf;

pub fn log_path() -> PathBuf {
    dispatch_app::session::conf_dir().join("crash.log")
}

fn now_text() -> String {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let (date, time) = dispatch_app::session::utc_text(t);
    format!("{date} {time}Z")
}

/// Append a line to the crash log.
pub fn log(msg: &str) {
    let _ = std::fs::create_dir_all(dispatch_app::session::conf_dir());
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path())
    {
        let _ = writeln!(
            f,
            "{} dispatch-gui {} ({}): {msg}",
            now_text(),
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS
        );
    }
}

/// Tell the operator: stderr, the crash log and (Windows) a message box.
pub fn report(msg: &str) {
    eprintln!("{msg}");
    log(msg);
    #[cfg(windows)]
    win::message_box(&format!(
        "{msg}\n\nThis was saved to {}",
        log_path().display()
    ));
}

/// Install the panic hook and (Windows) the fault handler. Call first thing in `main`.
pub fn install() {
    let _ = std::fs::create_dir_all(dispatch_app::session::conf_dir());
    std::panic::set_hook(Box::new(|info| {
        let bt = std::backtrace::Backtrace::force_capture();
        let msg = format!("Dispatch stopped with an error: {info}");
        eprintln!("{msg}\n{bt}");
        log(&format!("{msg}\n{bt}"));
        #[cfg(windows)]
        win::message_box(&format!(
            "{msg}\n\nDetails were saved to {}",
            log_path().display()
        ));
    }));
    #[cfg(windows)]
    win::install_fault_handler();
}

/// Windows: show console output when started with `--console` (from a Command Prompt, the
/// output goes to that window; otherwise a new console opens).
pub fn console() {
    #[cfg(windows)]
    win::console();
}

#[cfg(windows)]
mod win {
    use std::os::raw::c_void;

    #[repr(C)]
    struct ExceptionRecord {
        code: u32,
        flags: u32,
        record: *const ExceptionRecord,
        address: *const c_void,
    }

    #[repr(C)]
    struct ExceptionPointers {
        record: *const ExceptionRecord,
        context: *const c_void,
    }

    type Filter = unsafe extern "system" fn(*const ExceptionPointers) -> i32;

    #[link(name = "kernel32")]
    extern "system" {
        fn SetUnhandledExceptionFilter(f: Option<Filter>) -> Option<Filter>;
        fn AttachConsole(pid: u32) -> i32;
        fn AllocConsole() -> i32;
        fn GetModuleHandleExW(flags: u32, addr: *const u16, module: *mut *mut c_void) -> i32;
        fn GetModuleFileNameW(module: *mut c_void, name: *mut u16, size: u32) -> u32;
    }

    #[link(name = "user32")]
    extern "system" {
        fn MessageBoxW(wnd: *mut c_void, text: *const u16, caption: *const u16, kind: u32) -> i32;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// The DLL or program holding `addr`.
    fn module_of(addr: *const c_void) -> String {
        const FROM_ADDRESS: u32 = 0x4;
        const UNCHANGED_REFCOUNT: u32 = 0x2;
        let mut h: *mut c_void = std::ptr::null_mut();
        let mut buf = [0u16; 260];
        unsafe {
            if GetModuleHandleExW(FROM_ADDRESS | UNCHANGED_REFCOUNT, addr as *const u16, &mut h)
                == 0
            {
                return "unknown module".into();
            }
            let n = GetModuleFileNameW(h, buf.as_mut_ptr(), buf.len() as u32) as usize;
            String::from_utf16_lossy(&buf[..n.min(buf.len())])
        }
    }

    unsafe extern "system" fn on_fault(p: *const ExceptionPointers) -> i32 {
        let (code, addr) = if !p.is_null() && !(*p).record.is_null() {
            ((*(*p).record).code, (*(*p).record).address)
        } else {
            (0, std::ptr::null())
        };
        super::log(&format!(
            "crashed: exception 0x{code:08X} at {addr:p} in {}. If this happens at start-up, \
             try another graphics backend: in a Command Prompt, set WGPU_BACKEND=dx12 \
             (or gl, or vulkan), then start Dispatch.exe from the same window",
            module_of(addr)
        ));
        0 // EXCEPTION_CONTINUE_SEARCH: let Windows end the program and record it as usual
    }

    pub fn install_fault_handler() {
        unsafe {
            SetUnhandledExceptionFilter(Some(on_fault));
        }
    }

    pub fn message_box(text: &str) {
        const MB_ICONERROR: u32 = 0x10;
        let (t, c) = (wide(text), wide("Dispatch"));
        unsafe {
            MessageBoxW(std::ptr::null_mut(), t.as_ptr(), c.as_ptr(), MB_ICONERROR);
        }
    }

    pub fn console() {
        const ATTACH_PARENT_PROCESS: u32 = 0xFFFF_FFFF;
        unsafe {
            if AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
                AllocConsole();
            }
        }
    }
}
