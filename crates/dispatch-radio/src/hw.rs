// SPDX-License-Identifier: GPL-3.0-or-later
//! Sound card (48 kHz, cpal) and PTT (`dispatch_app::ptt`) behind the station's `Air` trait.
//!
//! Each stream keeps a running sample count. A smoothed mapping from count to UTC is updated on
//! every callback (it follows the card's clock error, -4.3 ppm on the measured Digirig, and
//! averages out callback jitter). Receive windows are cut out of a ring buffer by UTC and
//! converted 4:1 to 12 kHz; transmissions are converted 1:4 and scheduled by UTC.
//!
//! Listening (SWL): optionally the received audio also plays on another output device (the
//! computer's speakers), straight from the input callback through a short buffer. `MONITOR`
//! turns it on and off and sets its volume while the radio runs.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream};
use dispatch_app::air::Air;
use dispatch_app::ptt::Ptt;
use dispatch_core::resample::{decimate4, interpolate4};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const RATE: u32 = 48_000;
const RING_S: usize = 320; // longer than the longest `record` window (300 s)
const MARGIN: i64 = 128; // 48 kHz samples of margin around a window for the decimator
const PTT_LEAD_S: f64 = 0.2;
const PTT_TAIL_S: f64 = 0.1;
const CUT_FADE_N: usize = 240; // 5 ms at 48 kHz: a halted transmission fades, without a click

/// Playing the received audio on the listening device: on or off, and its gain.
pub struct Monitor {
    on: AtomicBool,
    /// f32 bits of the linear gain.
    gain: AtomicU32,
    /// Muted while transmitting.
    tx: AtomicBool,
}

/// The listening control (the user interface sets it; the input callback reads it).
pub static MONITOR: Monitor = Monitor {
    on: AtomicBool::new(false),
    gain: AtomicU32::new(0x3f80_0000), // 1.0
    tx: AtomicBool::new(false),
};

impl Monitor {
    /// Play (or not) at `gain_db` (0 dB: as received).
    pub fn set(&self, on: bool, gain_db: f64) {
        self.on.store(on, Ordering::Relaxed);
        let g = 10f64.powf(gain_db.clamp(-40.0, 40.0) / 20.0) as f32;
        self.gain.store(g.to_bits(), Ordering::Relaxed);
    }

    fn gain(&self) -> Option<f32> {
        (self.on.load(Ordering::Relaxed) && !self.tx.load(Ordering::Relaxed))
            .then(|| f32::from_bits(self.gain.load(Ordering::Relaxed)))
    }
}

/// Audio on its way to the listening device.
#[derive(Default)]
struct MonState {
    buf: VecDeque<f32>,
    /// Playing (after enough was buffered); an empty buffer stops it until it fills again.
    running: bool,
}

/// A virtual loopback device (BlackHole, Loopback, Soundflower, VB-Cable): exact zeros there
/// just mean nothing is playing into it.
pub fn is_loopback(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    [
        "blackhole",
        "loopback",
        "soundflower",
        "vb-cable",
        "cable output",
    ]
    .iter()
    .any(|k| n.contains(k))
}

pub fn utc() -> f64 {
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

/// Wait until UTC `t`, or until `cut` turns true (looked at every 10 ms); true if `t` was reached.
fn sleep_unless(t: f64, cut: &dyn Fn() -> bool) -> bool {
    loop {
        if cut() {
            return false;
        }
        let d = t - utc();
        if d <= 0.0 {
            return true;
        }
        std::thread::sleep(Duration::from_secs_f64(d.min(0.01)));
    }
}

/// UTC of sample 0 of a stream, smoothed.
#[derive(Default)]
struct Clock {
    anchor: Option<f64>,
}

impl Clock {
    /// `count` samples have passed at UTC `now`.
    fn update(&mut self, count: u64, now: f64) {
        let est = now - count as f64 / RATE as f64;
        self.anchor = Some(match self.anchor {
            Some(a) if (est - a).abs() < 0.25 => a + 0.002 * (est - a),
            _ => est,
        });
    }
    fn time_of(&self, count: u64) -> Option<f64> {
        self.anchor.map(|a| a + count as f64 / RATE as f64)
    }
    fn index_of(&self, t: f64) -> Option<i64> {
        self.anchor.map(|a| ((t - a) * RATE as f64).round() as i64)
    }
}

#[derive(Default)]
struct InState {
    buf: VecDeque<f32>,
    first: u64, // sample index of buf[0]
    count: u64, // sample index after the newest sample
    clock: Clock,
    /// The listening device's buffer, if one is open.
    mon: Option<Arc<Mutex<MonState>>>,
}

#[derive(Default)]
struct OutState {
    queue: Vec<(u64, Arc<Vec<f32>>)>, // (start sample index, 48 kHz samples)
    count: u64,
    clock: Clock,
}

impl OutState {
    /// Cut the transmission that starts at sample `start` short, fading out from the next sample
    /// to be played. Returns the sample index where it now ends (`start`: nothing was played).
    fn cut(&mut self, start: u64) -> u64 {
        let count = self.count;
        let mut end = count.max(start);
        self.queue.retain_mut(|(s, x)| {
            if *s != start {
                return true;
            }
            if count <= start {
                return false;
            }
            let from = ((count - start) as usize).min(x.len());
            let x = Arc::make_mut(x);
            x.truncate(from + CUT_FADE_N);
            for (i, v) in x[from..].iter_mut().enumerate() {
                *v *= 1.0 - (i + 1) as f32 / CUT_FADE_N as f32;
            }
            end = start + x.len() as u64;
            true
        });
        end
    }
}

fn device_name(d: &cpal::Device) -> String {
    d.name().unwrap_or_else(|_| "?".into())
}

/// Find an audio device by part of its name; without a name, the first whose name contains
/// "USB" (both Digirig models use a CM108 that appears as a USB audio device), else the system
/// default.
pub fn find_device(input: bool, name: Option<&str>) -> Result<cpal::Device, String> {
    let host = cpal::default_host();
    let devs: Vec<cpal::Device> = if input {
        host.input_devices().map_err(|e| e.to_string())?.collect()
    } else {
        host.output_devices().map_err(|e| e.to_string())?.collect()
    };
    let what = if input { "input" } else { "output" };
    if let Some(n) = name {
        let n = n.to_lowercase();
        return devs
            .into_iter()
            .find(|d| device_name(d).to_lowercase().contains(&n))
            .ok_or(format!(
                "no audio {what} device matching '{n}' (see: dispatch-station devices)"
            ));
    }
    if let Some(d) = devs.into_iter().find(|d| device_name(d).contains("USB")) {
        return Ok(d);
    }
    let d = if input {
        host.default_input_device()
    } else {
        host.default_output_device()
    };
    d.ok_or(format!("no audio {what} device"))
}

/// The names of the audio input (or output) devices, for choosing one.
pub fn device_names(input: bool) -> Vec<String> {
    let host = cpal::default_host();
    let devs: Vec<cpal::Device> = match if input {
        host.input_devices().map(|d| d.collect())
    } else {
        host.output_devices().map(|d| d.collect())
    } {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    let mut names: Vec<String> = devs.iter().map(device_name).collect();
    names.dedup();
    names
}

fn fmt_rank(f: SampleFormat) -> u8 {
    match f {
        SampleFormat::F32 => 0,
        SampleFormat::I16 => 1,
        SampleFormat::I32 => 2,
        SampleFormat::U16 => 3,
        _ => 9,
    }
}

/// A 48 kHz configuration of the device, preferring f32 and fewer channels.
fn config_48k(d: &cpal::Device, input: bool) -> Result<cpal::SupportedStreamConfig, String> {
    let ranges: Vec<cpal::SupportedStreamConfigRange> = if input {
        d.supported_input_configs()
            .map_err(|e| e.to_string())?
            .collect()
    } else {
        d.supported_output_configs()
            .map_err(|e| e.to_string())?
            .collect()
    };
    ranges
        .into_iter()
        .filter(|r| r.min_sample_rate().0 <= RATE && r.max_sample_rate().0 >= RATE)
        .filter(|r| fmt_rank(r.sample_format()) < 9)
        .min_by_key(|r| (fmt_rank(r.sample_format()), r.channels()))
        .map(|r| r.with_sample_rate(cpal::SampleRate(RATE)))
        .ok_or(format!("{} does not offer 48 kHz", device_name(d)))
}

/// Whether the device can run at 48 kHz (for `devices`).
pub fn supports_48k(d: &cpal::Device, input: bool) -> bool {
    config_48k(d, input).is_ok()
}

fn input_stream(d: &cpal::Device, st: Arc<Mutex<InState>>) -> Result<Stream, String> {
    let cfg = config_48k(d, true)?;
    let fmt = cfg.sample_format();
    let config = cfg.config();
    match fmt {
        SampleFormat::F32 => input_stream_t::<f32>(d, &config, st),
        SampleFormat::I16 => input_stream_t::<i16>(d, &config, st),
        SampleFormat::I32 => input_stream_t::<i32>(d, &config, st),
        SampleFormat::U16 => input_stream_t::<u16>(d, &config, st),
        f => Err(format!("unsupported sample format {f:?}")),
    }
}

fn input_stream_t<T>(
    d: &cpal::Device,
    config: &cpal::StreamConfig,
    st: Arc<Mutex<InState>>,
) -> Result<Stream, String>
where
    T: cpal::SizedSample,
    f32: cpal::FromSample<T>,
{
    let ch = config.channels.max(1) as usize;
    d.build_input_stream(
        config,
        move |data: &[T], _: &cpal::InputCallbackInfo| {
            let now = utc();
            let mut s = st.lock().unwrap();
            for frame in data.chunks(ch) {
                s.buf.push_back(frame[0].to_sample::<f32>()); // first channel (Digirig: mono)
            }
            s.count += (data.len() / ch) as u64;
            if let (Some(m), Some(g)) = (&s.mon, MONITOR.gain()) {
                let mut m = m.lock().unwrap();
                for frame in data.chunks(ch) {
                    m.buf.push_back(frame[0].to_sample::<f32>() * g);
                }
                // the two cards' clocks differ a little: keep the delay under 0.3 s
                let max = RATE as usize * 3 / 10;
                while m.buf.len() > max {
                    m.buf.pop_front();
                }
            }
            let max = RING_S * RATE as usize;
            while s.buf.len() > max {
                s.buf.pop_front();
                s.first += 1;
            }
            let c = s.count;
            s.clock.update(c, now);
        },
        |e| eprintln!("audio input error: {e}"),
        None,
    )
    .map_err(|e| e.to_string())
}

fn output_stream(d: &cpal::Device, st: Arc<Mutex<OutState>>) -> Result<Stream, String> {
    let cfg = config_48k(d, false)?;
    let fmt = cfg.sample_format();
    let config = cfg.config();
    match fmt {
        SampleFormat::F32 => output_stream_t::<f32>(d, &config, st),
        SampleFormat::I16 => output_stream_t::<i16>(d, &config, st),
        SampleFormat::I32 => output_stream_t::<i32>(d, &config, st),
        SampleFormat::U16 => output_stream_t::<u16>(d, &config, st),
        f => Err(format!("unsupported sample format {f:?}")),
    }
}

fn output_stream_t<T>(
    d: &cpal::Device,
    config: &cpal::StreamConfig,
    st: Arc<Mutex<OutState>>,
) -> Result<Stream, String>
where
    T: cpal::SizedSample + cpal::FromSample<f32>,
{
    let ch = config.channels.max(1) as usize;
    d.build_output_stream(
        config,
        move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
            let now = utc();
            let mut s = st.lock().unwrap();
            let c0 = s.count;
            s.clock.update(c0, now);
            for (j, frame) in data.chunks_mut(ch).enumerate() {
                let k = c0 + j as u64;
                let mut v = 0.0f32;
                for (start, x) in &s.queue {
                    if k >= *start && k < start + x.len() as u64 {
                        v += x[(k - start) as usize];
                    }
                }
                let v = v.clamp(-1.0, 1.0);
                for o in frame.iter_mut() {
                    *o = T::from_sample(v);
                }
            }
            s.count += (data.len() / ch) as u64;
            let c = s.count;
            s.queue.retain(|(start, x)| start + (x.len() as u64) > c);
        },
        |e| eprintln!("audio output error: {e}"),
        None,
    )
    .map_err(|e| e.to_string())
}

fn monitor_stream(d: &cpal::Device, st: Arc<Mutex<MonState>>) -> Result<Stream, String> {
    let cfg = config_48k(d, false)?;
    let fmt = cfg.sample_format();
    let config = cfg.config();
    match fmt {
        SampleFormat::F32 => monitor_stream_t::<f32>(d, &config, st),
        SampleFormat::I16 => monitor_stream_t::<i16>(d, &config, st),
        SampleFormat::I32 => monitor_stream_t::<i32>(d, &config, st),
        SampleFormat::U16 => monitor_stream_t::<u16>(d, &config, st),
        f => Err(format!("unsupported sample format {f:?}")),
    }
}

fn monitor_stream_t<T>(
    d: &cpal::Device,
    config: &cpal::StreamConfig,
    st: Arc<Mutex<MonState>>,
) -> Result<Stream, String>
where
    T: cpal::SizedSample + cpal::FromSample<f32>,
{
    let ch = config.channels.max(1) as usize;
    d.build_output_stream(
        config,
        move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
            let mut m = st.lock().unwrap();
            // start once 60 ms is waiting, so small timing differences don't click
            if !m.running && m.buf.len() >= RATE as usize * 6 / 100 {
                m.running = true;
            }
            for frame in data.chunks_mut(ch) {
                let v = if m.running {
                    m.buf.pop_front().unwrap_or(0.0)
                } else {
                    0.0
                };
                for o in frame.iter_mut() {
                    *o = T::from_sample(v.clamp(-1.0, 1.0));
                }
            }
            if m.buf.is_empty() {
                m.running = false;
            }
        },
        |e| eprintln!("listening audio error: {e}"),
        None,
    )
    .map_err(|e| e.to_string())
}

/// The radio: Digirig (or any 48 kHz sound card) with serial or no PTT.
pub struct HwAir {
    input: Arc<Mutex<InState>>,
    output: Arc<Mutex<OutState>>,
    ptt: Arc<Mutex<Ptt>>,
    tx_gain: f32,
    _streams: (Stream, Stream),
    /// The listening device's stream, if one is open.
    _monitor: Option<Stream>,
}

impl HwAir {
    /// `tx_dbfs`: peak level of transmitted audio, dB relative to full scale.
    pub fn open(
        input: Option<&str>,
        output: Option<&str>,
        ptt: Arc<Mutex<Ptt>>,
        tx_dbfs: f64,
    ) -> Result<HwAir, String> {
        let di = find_device(true, input)?;
        let dout = find_device(false, output)?;
        eprintln!("audio in:  {}", device_name(&di));
        eprintln!("audio out: {}", device_name(&dout));
        let ist = Arc::new(Mutex::new(InState::default()));
        let ost = Arc::new(Mutex::new(OutState::default()));
        let si = input_stream(&di, ist.clone())?;
        let so = output_stream(&dout, ost.clone())?;
        si.play().map_err(|e| e.to_string())?;
        so.play().map_err(|e| e.to_string())?;
        let air = HwAir {
            input: ist,
            output: ost,
            ptt,
            tx_gain: 10f64.powf(tx_dbfs / 20.0) as f32,
            _streams: (si, so),
            _monitor: None,
        };
        // wait for both streams to run
        let t = utc();
        while air.input.lock().unwrap().count < RATE as u64 / 10
            || air.output.lock().unwrap().count == 0
        {
            if utc() - t > 3.0 {
                return Err(
                    "audio streams did not start (on macOS: allow microphone access for \
                            Terminal in System Settings > Privacy & Security)"
                        .into(),
                );
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        // A real input is never exactly silent: zeros mean the OS is withholding the microphone.
        std::thread::sleep(Duration::from_millis(300));
        // (A loopback device such as BlackHole is silent until something plays into it.)
        let loopback = is_loopback(&device_name(&di));
        if !loopback && air.recent_48k(0.25).iter().all(|&v| v == 0.0) {
            eprintln!(
                "warning: the audio input is exact digital silence; on macOS allow microphone \
                 access for this terminal app (System Settings > Privacy & Security > \
                 Microphone) or run in Terminal rather than over SSH"
            );
        }
        Ok(air)
    }

    /// Also play the received audio on the output device whose name contains `name` (the
    /// computer's speakers), whenever `MONITOR` is on.
    pub fn with_monitor(mut self, name: &str) -> Result<HwAir, String> {
        let d = find_device(false, Some(name))?;
        eprintln!("listening: {}", device_name(&d));
        let st = Arc::new(Mutex::new(MonState::default()));
        let s = monitor_stream(&d, st.clone())?;
        s.play().map_err(|e| e.to_string())?;
        self.input.lock().unwrap().mon = Some(st);
        self._monitor = Some(s);
        Ok(self)
    }

    /// Raw 48 kHz input of the last `seconds` (for `levels`).
    pub fn recent_48k(&self, seconds: f64) -> Vec<f32> {
        let s = self.input.lock().unwrap();
        let n = ((seconds * RATE as f64) as usize).min(s.buf.len());
        s.buf.iter().skip(s.buf.len() - n).cloned().collect()
    }
}

impl HwAir {
    fn key(&self, on: bool) {
        MONITOR.tx.store(on, Ordering::Relaxed);
        if let Err(e) = self.ptt.lock().unwrap().set(on) {
            eprintln!("PTT error: {e}");
        }
    }
}

impl Drop for HwAir {
    fn drop(&mut self) {
        self.key(false);
    }
}

impl Air for HwAir {
    fn now(&self) -> f64 {
        utc()
    }

    fn capture(&mut self, t0: f64, t1: f64) -> Vec<f64> {
        let n12 = ((t1 - t0) * 12_000.0).round().max(0.0) as usize;
        // wait until the input stream has passed t1 (plus the decimator margin)
        let waited = utc();
        loop {
            {
                let s = self.input.lock().unwrap();
                if let Some(tc) = s.clock.time_of(s.count) {
                    if tc >= t1 + 0.02 + MARGIN as f64 / RATE as f64 {
                        break;
                    }
                }
            }
            if utc() > t1.max(waited) + 2.0 {
                eprintln!("warning: audio input stalled; window filled with silence");
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let s = self.input.lock().unwrap();
        let i0 = match s.clock.index_of(t0) {
            Some(i) => i - MARGIN,
            None => return vec![0.0; n12],
        };
        let len = 4 * n12 + 2 * MARGIN as usize;
        let mut x = vec![0.0f64; len];
        for (j, v) in x.iter_mut().enumerate() {
            let k = i0 + j as i64;
            if k >= s.first as i64 && k < s.count as i64 {
                *v = s.buf[(k - s.first as i64) as usize] as f64;
            }
        }
        drop(s);
        let y = decimate4(&x);
        let m = (MARGIN / 4) as usize;
        let mut out: Vec<f64> = y.into_iter().skip(m).take(n12).collect();
        out.resize(n12, 0.0);
        out
    }

    fn transmit(&mut self, t0: f64, x: &[f64]) {
        self.transmit_until(t0, x, &|| false);
    }

    fn transmit_until(&mut self, t0: f64, x: &[f64], cut: &dyn Fn() -> bool) -> bool {
        let up: Vec<f32> = interpolate4(x)
            .into_iter()
            .map(|v| v as f32 * self.tx_gain)
            .collect();
        let n = up.len();
        let start = {
            let mut s = self.output.lock().unwrap();
            let earliest = s.count + (RATE as f64 * (PTT_LEAD_S + 0.05)) as u64;
            let want = s.clock.index_of(t0).unwrap_or(0).max(0) as u64;
            let start = want.max(earliest);
            if start > want + RATE as u64 / 10 {
                eprintln!(
                    "warning: transmission {:.2} s late",
                    (start - want) as f64 / RATE as f64
                );
            }
            s.queue.push((start, Arc::new(up)));
            start
        };
        let ts = self
            .output
            .lock()
            .unwrap()
            .clock
            .time_of(start)
            .unwrap_or(t0);
        if !sleep_unless(ts - PTT_LEAD_S, cut) {
            self.output.lock().unwrap().cut(start);
            return true; // before keying
        }
        self.key(true);
        let done = sleep_unless(ts + n as f64 / RATE as f64, cut);
        if !done {
            let end = {
                let mut s = self.output.lock().unwrap();
                let end = s.cut(start);
                s.clock.time_of(end)
            };
            // (never later than the whole transmission would have ended)
            sleep_until(end.unwrap_or(0.0).min(ts + n as f64 / RATE as f64));
        }
        sleep_until(utc() + PTT_TAIL_S);
        self.key(false);
        !done
    }

    fn idle_until(&mut self, t: f64) {
        sleep_until(t);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn out(count: u64) -> OutState {
        OutState {
            queue: vec![(1000, Arc::new(vec![1.0; 48_000]))],
            count,
            ..Default::default()
        }
    }

    #[test]
    fn cutting_fades_out_at_once() {
        let mut s = out(11_000);
        assert_eq!(s.cut(1000), 11_000 + CUT_FADE_N as u64);
        let x = &s.queue[0].1;
        assert_eq!(x.len(), 10_000 + CUT_FADE_N);
        assert_eq!(x[9_999], 1.0); // played already
        assert!(x[10_000..].windows(2).all(|w| w[1] < w[0]));
        assert!(x[x.len() - 1].abs() < 1e-6);
    }

    #[test]
    fn cutting_before_the_start_or_near_the_end() {
        // not started: nothing is left to play
        let mut s = out(500);
        assert_eq!(s.cut(1000), 1000);
        assert!(s.queue.is_empty());
        // fewer samples left than the fade: it ends where it would have
        let mut s = out(48_990);
        assert_eq!(s.cut(1000), 49_000);
        assert_eq!(s.queue[0].1.len(), 48_000);
        // another transmission is left alone
        let mut s = out(11_000);
        s.cut(7);
        assert_eq!(s.queue[0].1.len(), 48_000);
    }

    #[test]
    fn waiting_stops_when_cut() {
        assert!(sleep_unless(utc() + 0.03, &|| false));
        let t = utc();
        assert!(!sleep_unless(t + 60.0, &|| utc() > t + 0.05));
        assert!(utc() - t < 10.0);
    }
}
