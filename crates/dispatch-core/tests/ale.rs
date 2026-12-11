//! Short ALE frame (Annex F vectors) and the ALE procedure (spec 8.5), including a sample-level
//! exchange through noise.

use dispatch_core::ale::{data_parts, Outcome, RState, Responder, Sender, SubSlot, Tx};
use dispatch_core::channel::{self, add_noise, Link, Rng};
use dispatch_core::frame::encode_frame;
use dispatch_core::ident;
use dispatch_core::ldpc::Ldpc;
use dispatch_core::rx::{Observation, Receiver};
use dispatch_core::short::*;
use dispatch_core::textcodec::Model;
use dispatch_core::util::{bytes_to_bits, from_hex};
use dispatch_core::{crc, tx, FS};
use std::collections::HashMap;

const DATA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/");

fn short_cases() -> Vec<HashMap<String, String>> {
    let t = std::fs::read_to_string(format!("{DATA}short_vectors.txt")).unwrap();
    let mut out = Vec::new();
    let mut cur: HashMap<String, String> = HashMap::new();
    for l in t.lines().filter(|l| !l.starts_with('#')) {
        if l.trim().is_empty() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            continue;
        }
        let (k, v) = l.split_once(": ").unwrap();
        cur.insert(k.into(), v.trim().into());
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn read_wav(name: &str) -> Vec<f64> {
    let b = std::fs::read(format!("{DATA}{name}")).unwrap();
    let mut i = 12;
    while &b[i..i + 4] != b"data" {
        let sz = u32::from_le_bytes(b[i + 4..i + 8].try_into().unwrap()) as usize;
        i += 8 + sz;
    }
    let n = u32::from_le_bytes(b[i + 4..i + 8].try_into().unwrap()) as usize;
    b[i + 8..i + 8 + n]
        .chunks(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]) as f64 / 32768.0)
        .collect()
}

#[test]
fn annex_f_bit_pipeline() {
    let code = Ldpc::short();
    for c in short_cases() {
        let payload = bytes_to_bits(&from_hex(&c["payload"]).unwrap(), S_PAYLOAD_BITS);
        let info = crc::add_crc(&payload);
        assert_eq!(
            info,
            bytes_to_bits(&from_hex(&c["info"]).unwrap(), 120),
            "{}",
            c["case"]
        );
        let cw = code.encode(&info);
        assert_eq!(
            cw,
            bytes_to_bits(&from_hex(&c["codeword"]).unwrap(), 360),
            "{}",
            c["case"]
        );
        let tones: Vec<u8> = c["tones"]
            .split_whitespace()
            .map(|t| t.parse().unwrap())
            .collect();
        assert_eq!(encode_short(&code, &payload), tones, "{}", c["case"]);
    }
}

#[test]
fn annex_f_waveform_matches_within_one_lsb() {
    let code = Ldpc::short();
    let c = short_cases()
        .into_iter()
        .find(|c| c["case"] == "random_seed5")
        .unwrap();
    let payload = bytes_to_bits(&from_hex(&c["payload"]).unwrap(), S_PAYLOAD_BITS);
    let x = modulate_short(&encode_short(&code, &payload));
    let w = read_wav("short_random_seed5.wav");
    assert_eq!(w.len(), x.len());
    assert_eq!(x.len(), S_SAMPLES);
    let worst = x
        .iter()
        .zip(&w)
        .map(|(a, b)| ((a * 16384.0).round() - b * 32768.0).abs())
        .fold(0.0, f64::max);
    assert!(worst <= 1.0, "largest sample difference {} LSB", worst);
}

fn kq() -> u32 {
    ident::pack("KQ4TGD").unwrap()
}
fn w1() -> u32 {
    ident::pack("W1AW").unwrap()
}

#[test]
fn short_payload_fields_round_trip() {
    let infos = [
        (
            FrameType::Call,
            Info::Call {
                parts: 3,
                priority: Priority::Emergency,
            },
        ),
        (
            FrameType::Resp,
            Info::Resp {
                snr_db: -17,
                accept: true,
            },
        ),
        (
            FrameType::Resp,
            Info::Resp {
                snr_db: 31,
                accept: false,
            },
        ),
        (
            FrameType::Ack,
            Info::Ack {
                bitmap: 0b1010_0101,
                snr_db: -32,
            },
        ),
        (FrameType::Poll, Info::None),
        (FrameType::Term, Info::None),
        (FrameType::Sound, Info::None),
    ];
    for (t, info) in infos {
        let f = ShortFrame::new(t, true, 42, kq(), w1(), info);
        let b = f.to_bits();
        assert_eq!(b.len(), 104);
        let g = ShortFrame::from_bits(&b).unwrap();
        assert_eq!(g, f);
        assert_eq!(g.info(), info);
    }
    // DATA is never a short frame; reserved type 9 is rejected.
    let mut b = ShortFrame::new(FrameType::Poll, false, 1, kq(), w1(), Info::None).to_bits();
    b[0..4].copy_from_slice(&[0, 0, 0, 0]);
    assert!(ShortFrame::from_bits(&b).is_none());
    b[0..4].copy_from_slice(&[1, 0, 0, 1]);
    assert!(ShortFrame::from_bits(&b).is_none());
}

#[test]
fn short_receiver_finds_frames_in_a_subslot() {
    let rx = ShortReceiver::new();
    let mut rng = Rng::new(7);
    for (k, snr) in [(0usize, 0.0), (1, -12.0), (2, -15.0)] {
        let f = ShortFrame::new(
            FrameType::Ack,
            false,
            9,
            w1(),
            kq(),
            Info::Ack {
                bitmap: 5,
                snr_db: -3,
            },
        );
        let a = short_audio(rx.code(), &f);
        let mut y = vec![0.0; 15 * FS];
        let s0 = FS / 2 + 1700 * k; // 0.5 s plus up to 0.28 s of clock error
        y[s0..s0 + a.len()]
            .iter_mut()
            .zip(&a)
            .for_each(|(v, s)| *v = *s);
        add_noise(&mut y, snr, &mut rng);
        let got = rx.receive(&y);
        assert_eq!(got.len(), 1, "snr {snr}");
        assert_eq!(got[0].frame, f);
        assert!(
            (got[0].start as isize - s0 as isize).abs() <= 64,
            "start {}",
            got[0].start
        );
        if snr < 0.0 {
            assert!(
                (got[0].snr_db - snr).abs() < 3.0,
                "snr est {} vs {}",
                got[0].snr_db,
                snr
            );
        }
    }
    // Noise alone: nothing.
    let mut y = vec![0.0; 15 * FS];
    add_noise(&mut y, 0.0, &mut rng);
    assert!(rx.receive(&y).is_empty());
}

const MSG: &str = "SHELTER AT LINCOLN ELEMENTARY IS OPEN WITH 40 COTS, WATER FOR 3 DAYS AND A \
GENERATOR. NEED BLANKETS, INFANT FORMULA AND TWO VOLUNTEERS FOR THE NIGHT SHIFT. ROADS FROM THE \
NORTH ARE CLEAR; THE BRIDGE ON ROUTE 17 IS CLOSED TO TRUCKS. NEXT REPORT AT 1800 LOCAL.";

#[test]
fn procedure_with_lost_frames_state_level() {
    // Pure state machines; frames are passed directly. Losses: first RESP, part 1 in the first
    // round, the first ACK.
    let m = Model::v1();
    let parts = data_parts(MSG, &m, "KQ4TGD", "W1AW", 17, false).unwrap();
    assert!(parts.len() >= 2, "{} parts", parts.len());
    let mut s = Sender::new(kq(), w1(), 17, false, Priority::Routine, parts.clone());
    let mut r = Responder::new(w1(), false);
    let nodec = |_: &[f64]| None;
    let (mut resp_lost, mut ack_lost, mut part1_lost) = (false, false, false);
    for _ in 0..40 {
        let plan = s.plan();
        let (shorts, obs) = match &plan.tx {
            Tx::Short(SubSlot::A, f) => (
                vec![ShortDecoded {
                    frame: f.clone(),
                    start: 0,
                    freq_offset: 0.0,
                    snr_db: -5.0,
                }],
                None,
            ),
            Tx::Data(p) => {
                let k = parts.iter().position(|q| q == p).unwrap();
                let lost = k == 1 && !part1_lost;
                part1_lost |= lost;
                let o = Observation {
                    llr: vec![0.0; 1152],
                    sync_metric: 10.0,
                    snr_db: -5.0,
                    start: 6000,
                    decoded: (!lost).then(|| p.clone()),
                };
                (vec![], Some(o))
            }
            _ => (vec![], None),
        };
        let reply = r.slot(&shorts, obs.as_ref(), &nodec);
        if plan.listen_b {
            let heard: Vec<ShortFrame> = match reply {
                Some(f) if f.ftype == FrameType::Resp && !resp_lost => {
                    resp_lost = true;
                    vec![]
                }
                Some(f) if f.ftype == FrameType::Ack && !ack_lost => {
                    ack_lost = true;
                    vec![]
                }
                Some(f) => vec![f],
                None => vec![],
            };
            s.heard(&heard);
        }
        if s.outcome().is_some() && *r.state() == RState::Finished {
            break;
        }
    }
    assert_eq!(s.outcome(), Some(Outcome::Delivered));
    assert_eq!(*r.state(), RState::Finished);
    assert_eq!(r.message(&m, false).unwrap(), MSG);
    // CALL x2, round of n, POLL x2, round of 1, POLL, TERM.
    assert_eq!(s.slots_used() as usize, 2 + parts.len() + 2 + 1 + 1 + 1);
}

/// One slot of audio at 12 kHz with a frame starting at `at` samples.
fn place(buf: &mut [f64], at: usize, a: &[f64]) {
    buf[at..at + a.len()]
        .iter_mut()
        .zip(a)
        .for_each(|(v, s)| *v += s);
}

/// One whole exchange with audio: both stations run their real receivers on noisy slots, with up
/// to 0.17 s of timing error. Returns the sender's outcome, slots used, the responder and the SNR
/// the sender was told.
fn session(snr: f64, seed: u64, text: &str) -> (Option<Outcome>, u32, Responder, Option<i8>) {
    session_on("awgn", snr, seed, text)
}

/// As `session`, over a named channel (`channel::preset`); each direction fades independently
/// for the whole session and has its own frequency offset (up to +-2 Hz).
fn session_on(
    chan: &str,
    snr: f64,
    seed: u64,
    text: &str,
) -> (Option<Outcome>, u32, Responder, Option<i8>) {
    let m = Model::v1();
    let data_code = Ldpc::data();
    let short_code = Ldpc::short();
    let drx = Receiver::new();
    let srx = ShortReceiver::new();
    let parts = data_parts(text, &m, "KQ4TGD", "W1AW", 33, false).unwrap();
    let mut s = Sender::new(kq(), w1(), 33, false, Priority::Priority, parts);
    let mut r = Responder::new(w1(), false);
    let mut rng = Rng::new(seed);
    let paths = channel::preset(chan).expect("unknown channel");
    let dur = 41.0 * 30.0;
    let fwd = Link::new(&paths, dur, 4.0 * rng.uniform() - 2.0, &mut rng);
    let back = Link::new(&paths, dur, 4.0 * rng.uniform() - 2.0, &mut rng);
    let half = 15 * FS;
    let dec = |l: &[f64]| drx.decode_llr(l);
    for slot in 0..41 {
        let plan = s.plan();
        let mut y = vec![0.0; 30 * FS];
        let jitter = (slot * 397 + seed as usize * 131) % 2000;
        let t0 = slot as f64 * 30.0 + 0.5 + jitter as f64 / FS as f64;
        match &plan.tx {
            Tx::Data(p) => place(
                &mut y,
                FS / 2 + jitter,
                &fwd.apply(&tx::modulate(&encode_frame(&data_code, p)), t0),
            ),
            Tx::Short(SubSlot::A, f) => place(
                &mut y,
                FS / 2 + jitter,
                &fwd.apply(&short_audio(&short_code, f), t0),
            ),
            _ => {}
        }
        add_noise(&mut y, snr, &mut rng);
        // Responder: short frames in sub-slot A, DATA over the whole slot.
        let shorts = srx.receive(&y[..half]);
        let obs = if shorts.is_empty() {
            drx.observe(&y)
        } else {
            None
        };
        let reply = r.slot(&shorts, obs.as_ref(), &dec);
        if plan.listen_b {
            let mut yb = vec![0.0; half];
            if let Some(f) = &reply {
                place(
                    &mut yb,
                    FS / 2 + jitter,
                    &back.apply(&short_audio(&short_code, f), t0 + 15.0),
                );
            }
            add_noise(&mut yb, snr, &mut rng);
            let heard: Vec<ShortFrame> = srx.receive(&yb).into_iter().map(|d| d.frame).collect();
            s.heard(&heard);
        }
        if s.outcome().is_some() {
            break;
        }
    }
    (s.outcome(), s.slots_used(), r, s.peer_snr())
}

#[test]
fn procedure_sample_level_through_noise() {
    let m = Model::v1();
    let (out, slots, r, peer_snr) = session(-12.0, 1, MSG);
    eprintln!(
        "sample-level exchange: {} slots, copies {:?}",
        slots,
        r.copies()
    );
    assert_eq!(out, Some(Outcome::Delivered));
    assert_eq!(*r.state(), RState::Finished);
    assert_eq!(r.message(&m, false).unwrap(), MSG);
    let snr_rep = peer_snr.unwrap() as f64;
    assert!((snr_rep + 12.0).abs() <= 3.0, "reported SNR {snr_rep}");
}

#[test]
fn procedure_sample_level_through_fading() {
    let m = Model::v1();
    let (out, slots, r, _) = session_on("moderate", -10.0, 3, MSG);
    eprintln!(
        "ITU Moderate exchange: {} slots, copies {:?}",
        slots,
        r.copies()
    );
    assert_eq!(out, Some(Outcome::Delivered));
    assert_eq!(r.message(&m, false).unwrap(), MSG);
}

/// Delivery statistics of the whole procedure at sample level (spec 8.9). Slow; run with
///   DISPATCH_ALE_CHAN=moderate DISPATCH_ALE_SNRS=-14,-16 DISPATCH_ALE_N=20 cargo test --release --test ale -- --ignored --nocapture
#[test]
#[ignore]
fn ale_sample_level_sweep() {
    let snrs: Vec<f64> = std::env::var("DISPATCH_ALE_SNRS")
        .unwrap_or("-16,-17,-18".into())
        .split(',')
        .map(|v| v.trim().parse().unwrap())
        .collect();
    let n: u64 = std::env::var("DISPATCH_ALE_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10);
    let threads = std::thread::available_parallelism()
        .map(|v| v.get())
        .unwrap_or(2) as u64;
    let chan = std::env::var("DISPATCH_ALE_CHAN").unwrap_or("awgn".into());
    let text = &MSG[..MSG.find("ROADS").unwrap()]; // about 3 parts' worth
    let np = data_parts(text, &Model::v1(), "KQ4TGD", "W1AW", 1, false)
        .unwrap()
        .len();
    eprintln!("{chan}, {np}-part message, {n} sessions per point");
    for snr in snrs {
        let res: Vec<(Option<Outcome>, u32, bool)> = std::thread::scope(|sc| {
            let hs: Vec<_> = (0..threads)
                .map(|t| {
                    let chan = chan.clone();
                    sc.spawn(move || {
                        (0..n)
                            .filter(|i| i % threads == t)
                            .map(|i| {
                                let (o, k, r, _) = session_on(&chan, snr, 1000 + i, text);
                                (
                                    o,
                                    k,
                                    r.message(&Model::v1(), false).as_deref() == Some(text),
                                )
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            hs.into_iter().flat_map(|h| h.join().unwrap()).collect()
        });
        let ok: Vec<&(Option<Outcome>, u32, bool)> = res
            .iter()
            .filter(|r| r.0 == Some(Outcome::Delivered) && r.2)
            .collect();
        let mean = ok.iter().map(|r| r.1 as f64).sum::<f64>() / ok.len().max(1) as f64;
        let fails: Vec<String> = res
            .iter()
            .filter(|r| r.0 != Some(Outcome::Delivered))
            .map(|r| format!("{:?}", r.0))
            .collect();
        eprintln!(
            "  {snr:+.0} dB: delivered {}/{}  mean {:.1} slots ({:.1} min)  failures {:?}",
            ok.len(),
            res.len(),
            mean,
            mean / 2.0,
            fails
        );
    }
}

#[test]
fn combining_decodes_copies_that_fail_alone() {
    // Spec 8.5: copies too weak to decode alone decode when their soft values are added.
    let code = Ldpc::data();
    let drx = Receiver::new();
    let p =
        data_parts("COMBINING TEST", &Model::v1(), "KQ4TGD", "W1AW", 5, false).unwrap()[0].clone();
    let a = tx::modulate(&encode_frame(&code, &p));
    let mut rng = Rng::new(11);
    let mut sum = vec![0.0; 1152];
    let mut alone = 0;
    let mut copies = 0;
    for _ in 0..3 {
        let mut y = vec![0.0; 30 * FS];
        place(&mut y, FS / 2, &a);
        add_noise(&mut y, -19.0, &mut rng);
        let Some(o) = drx.observe(&y) else { continue };
        copies += 1;
        alone += o.decoded.is_some() as usize;
        sum.iter_mut().zip(&o.llr).for_each(|(s, l)| *s += l);
    }
    eprintln!("combining: {copies} copies with sync, {alone} decoded alone");
    assert!(copies >= 2, "sync found on {copies} of 3 copies");
    assert!(
        alone < copies,
        "every copy decoded alone; test SNR too high"
    );
    assert_eq!(drx.decode_llr(&sum).as_deref(), Some(&p[..]));
}
