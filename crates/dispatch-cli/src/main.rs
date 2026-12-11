//! `dispatch`: command-line encoder and decoder for the Dispatch HF text mode.
//!
//!   dispatch encode --from CALL [--to CALL] [--text TEXT] OUT.wav     one 30 s slot, 12 kHz 16-bit
//!   dispatch decode FILE.wav...                                       print decoded frames
//!   dispatch results DIR OUT.txt                                      conformance results (spec 10.4)
//!
//! WAV input may be 12 kHz or 48 kHz (decimated by 4), 16-bit, mono or the first channel.

use dispatch_core::frame::{build_payload, encode_frame, parse_payload, Header};
use dispatch_core::ldpc::Ldpc;
use dispatch_core::resample::decimate4;
use dispatch_core::rx::Receiver;
use dispatch_core::textcodec::{decode_bits, encode_text, Model};
use dispatch_core::util::{bits_to_bytes, to_hex};
use dispatch_core::{tx, FS, SLOT_SAMPLES};
use std::path::{Path, PathBuf};
use std::process::exit;

fn die(msg: &str) -> ! {
    eprintln!("dispatch: {msg}");
    exit(2)
}

fn read_wav(path: &Path) -> Result<Vec<f64>, String> {
    let b = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if b.len() < 44 || &b[0..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return Err(format!("{}: not a WAV file", path.display()));
    }
    let (mut i, mut ch, mut rate, mut bits) = (12usize, 0u16, 0u32, 0u16);
    while i + 8 <= b.len() {
        let id = &b[i..i + 4];
        let sz = u32::from_le_bytes(b[i + 4..i + 8].try_into().unwrap()) as usize;
        if id == b"fmt " {
            ch = u16::from_le_bytes([b[i + 10], b[i + 11]]);
            rate = u32::from_le_bytes(b[i + 12..i + 16].try_into().unwrap());
            bits = u16::from_le_bytes([b[i + 22], b[i + 23]]);
        } else if id == b"data" {
            if bits != 16 || ch == 0 {
                return Err(format!("{}: need 16-bit PCM", path.display()));
            }
            let end = (i + 8 + sz).min(b.len());
            let step = 2 * ch as usize;
            let x: Vec<f64> = b[i + 8..end]
                .chunks_exact(step)
                .map(|c| i16::from_le_bytes([c[0], c[1]]) as f64 / 32768.0)
                .collect();
            return match rate {
                12_000 => Ok(x),
                48_000 => Ok(decimate4(&x)),
                r => Err(format!(
                    "{}: sample rate {r} Hz not supported (use 12000 or 48000)",
                    path.display()
                )),
            };
        }
        i += 8 + sz + (sz & 1);
    }
    Err(format!("{}: no data chunk", path.display()))
}

fn write_wav(path: &Path, x: &[f64]) -> std::io::Result<()> {
    let n = x.len() * 2;
    let mut b = Vec::with_capacity(44 + n);
    b.extend(b"RIFF");
    b.extend(((36 + n) as u32).to_le_bytes());
    b.extend(b"WAVEfmt ");
    b.extend(16u32.to_le_bytes());
    b.extend(1u16.to_le_bytes());
    b.extend(1u16.to_le_bytes());
    b.extend((FS as u32).to_le_bytes());
    b.extend((FS as u32 * 2).to_le_bytes());
    b.extend(2u16.to_le_bytes());
    b.extend(16u16.to_le_bytes());
    b.extend(b"data");
    b.extend((n as u32).to_le_bytes());
    for v in x {
        b.extend(((v.clamp(-1.0, 32767.0 / 32768.0) * 32768.0).round() as i16).to_le_bytes());
    }
    std::fs::write(path, b)
}

fn fit_slot(mut y: Vec<f64>) -> Vec<f64> {
    if y.len() < SLOT_SAMPLES {
        y.resize(SLOT_SAMPLES, 0.0);
    }
    y
}

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).map(|i| {
        args.get(i + 1)
            .cloned()
            .unwrap_or_else(|| die(&format!("{name} needs a value")))
    })
}

fn cmd_encode(args: &[String]) {
    let from = arg(args, "--from").unwrap_or_else(|| die("encode needs --from CALL"));
    let to = arg(args, "--to");
    let text = arg(args, "--text").unwrap_or_default();
    let out = args
        .last()
        .filter(|a| a.ends_with(".wav"))
        .unwrap_or_else(|| die("encode needs an output .wav"));
    let model = Model::v1();
    let bits = encode_text(&text, &model).unwrap_or_else(|e| die(&format!("{e:?}")));
    let payload =
        build_payload(&Header::default(), &from, to.as_deref(), &bits).unwrap_or_else(|e| {
            die(&format!(
                "{e:?} (use split/chained messages for longer text)"
            ))
        });
    let x = tx::modulate(&encode_frame(&Ldpc::data(), &payload));
    let mut slot = vec![0.0; SLOT_SAMPLES];
    let s0 = FS / 2;
    for (i, v) in x.iter().enumerate() {
        slot[s0 + i] = 0.5 * v; // -6 dBFS peak
    }
    write_wav(Path::new(out), &slot).unwrap_or_else(|e| die(&e.to_string()));
    println!(
        "wrote {out}: {} text bits of {} available, frame at 0.5 s",
        bits.len(),
        dispatch_core::frame::body_bits(to.is_some())
    );
}

fn cmd_decode(files: &[String]) {
    let rx = Receiver::new();
    let model = Model::v1();
    for f in files {
        let y = read_wav(Path::new(f)).unwrap_or_else(|e| die(&e));
        let got = rx.receive(&fit_slot(y));
        if got.is_empty() {
            println!("{f}: nothing decoded");
        }
        for d in got {
            match parse_payload(&d.payload) {
                Some(p) => println!(
                    "{f}: {} -> {}  SNR {:+.0} dB  offset {:+.1} Hz  start {:.2} s  part {}{}\n  {}",
                    p.sender,
                    p.dest.as_deref().unwrap_or("(all)"),
                    d.snr_db,
                    d.freq_offset,
                    d.start as f64 / FS as f64,
                    p.header.part,
                    if p.header.more == 1 { " (more follows)" } else { "" },
                    decode_bits(&p.body, &model, false)
                ),
                None => println!("{f}: frame with reserved identifier value, payload {}", to_hex(&bits_to_bytes(&d.payload))),
            }
        }
    }
}

fn cmd_results(dir: &str, out: &str) {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| die(&format!("{dir}: {e}")))
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().map(|x| x == "wav").unwrap_or(false))
        .collect();
    files.sort();
    let nthreads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let t0 = std::time::Instant::now();
    let chunks: Vec<Vec<PathBuf>> = (0..nthreads)
        .map(|k| files.iter().skip(k).step_by(nthreads).cloned().collect())
        .collect();
    let handles: Vec<_> = chunks
        .into_iter()
        .map(|chunk| {
            std::thread::spawn(move || {
                let rx = Receiver::new();
                let mut lines = Vec::new();
                for f in chunk {
                    let name = f.file_name().unwrap().to_string_lossy().into_owned();
                    match read_wav(&f) {
                        Ok(y) => {
                            for d in rx.receive(&fit_slot(y)) {
                                lines
                                    .push(format!("{name} {}", to_hex(&bits_to_bytes(&d.payload))));
                            }
                        }
                        Err(e) => eprintln!("{e}"),
                    }
                }
                lines
            })
        })
        .collect();
    let mut lines: Vec<String> = handles
        .into_iter()
        .flat_map(|h| h.join().unwrap())
        .collect();
    lines.sort();
    std::fs::write(out, lines.join("\n") + "\n").unwrap_or_else(|e| die(&e.to_string()));
    println!(
        "{} slots, {} frames decoded, {:.0} s on {} threads -> {out}",
        files.len(),
        lines.len(),
        t0.elapsed().as_secs_f64(),
        nthreads
    );
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(|s| s.as_str()) {
        Some("encode") => cmd_encode(&args[1..]),
        Some("decode") if args.len() > 1 => cmd_decode(&args[1..]),
        Some("results") if args.len() == 3 => cmd_results(&args[1], &args[2]),
        _ => {
            eprintln!(
                "usage:\n  dispatch encode --from CALL [--to CALL] [--text TEXT] OUT.wav\n  \
                 dispatch decode FILE.wav...\n  dispatch results DIR OUT.txt"
            );
            exit(2)
        }
    }
}
