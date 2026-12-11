//! Conformance against the frozen vectors of the specification (Annex C and Annex D).

use dispatch_core::frame::{build_payload, encode_frame, frame_tones, parse_payload, Header};
use dispatch_core::ldpc::Ldpc;
use dispatch_core::rx::Receiver;
use dispatch_core::textcodec::{canonical, decode_bits, display, encode_text, Model};
use dispatch_core::util::{bits_to_bytes, bytes_to_bits, from_hex, to_hex};
use dispatch_core::{crc, tx, PAYLOAD_BITS};
use std::collections::HashMap;

const DATA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/");

/// Minimal JSON string decoder (the vector files use \uXXXX, \", \\, \n).
fn json_str(s: &str) -> String {
    let s = s.trim();
    let b: Vec<char> = s[1..s.len() - 1].chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == '\\' {
            match b[i + 1] {
                'u' => {
                    let h: String = b[i + 2..i + 6].iter().collect();
                    out.push(char::from_u32(u32::from_str_radix(&h, 16).unwrap()).unwrap());
                    i += 6;
                    continue;
                }
                'n' => out.push('\n'),
                't' => out.push('\t'),
                c => out.push(c),
            }
            i += 2;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

fn annex_d_cases() -> Vec<HashMap<String, String>> {
    let text = std::fs::read_to_string(format!("{DATA}vectors.txt")).unwrap();
    let mut cases = Vec::new();
    let mut cur: Option<HashMap<String, String>> = None;
    for line in text.lines() {
        if let Some(name) = line.strip_prefix("case: ") {
            if let Some(c) = cur.take() {
                cases.push(c);
            }
            cur = Some(HashMap::from([("case".to_string(), name.to_string())]));
        } else if let (Some(c), Some((k, v))) = (cur.as_mut(), line.split_once(": ")) {
            if !line.starts_with('#') && !line.starts_with("file:") {
                c.insert(k.to_string(), v.to_string());
            }
        }
    }
    cases.extend(cur);
    cases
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
fn annex_d_bit_pipeline() {
    let code = Ldpc::data();
    let model = Model::v1();
    let cases = annex_d_cases();
    assert_eq!(cases.len(), 6);
    for c in &cases {
        let payload = bytes_to_bits(&from_hex(&c["payload"]).unwrap(), PAYLOAD_BITS);
        if let Some(t) = c.get("text") {
            // the text cases: rebuild the payload from sender, destination and compose-buffer text
            let text = json_str(t);
            let dest = (c["dest"] != "None").then(|| c["dest"].as_str());
            let bits = encode_text(&text, &model).unwrap();
            let built = build_payload(&Header::default(), &c["sender"], dest, &bits).unwrap();
            assert_eq!(built, payload, "payload of {}", c["case"]);
            let p = parse_payload(&payload).unwrap();
            assert_eq!(p.sender, c["sender"]);
            assert_eq!(decode_bits(&p.body, &model, false), json_str(&c["shown"]));
            assert_eq!(
                decode_bits(&p.body, &model, true),
                canonical(&text, &model.dict).unwrap()
            );
            assert_eq!(display(&text, &model.dict).unwrap(), json_str(&c["shown"]));
        }
        let info = crc::add_crc(&payload);
        assert_eq!(
            to_hex(&bits_to_bytes(&info)),
            c["info"],
            "info of {}",
            c["case"]
        );
        let cw = code.encode(&info);
        assert_eq!(
            to_hex(&bits_to_bytes(&cw)),
            c["codeword"],
            "codeword of {}",
            c["case"]
        );
        let tones: Vec<u8> = c["tones"]
            .split_whitespace()
            .map(|v| v.parse().unwrap())
            .collect();
        assert_eq!(
            frame_tones(&encode_frame(&code, &payload)),
            tones,
            "tones of {}",
            c["case"]
        );
    }
}

#[test]
fn annex_d_waveform_matches_within_one_lsb() {
    let code = Ldpc::data();
    let c = annex_d_cases()
        .into_iter()
        .find(|c| c["case"] == "random_seed1")
        .unwrap();
    let payload = bytes_to_bits(&from_hex(&c["payload"]).unwrap(), PAYLOAD_BITS);
    let x = tx::modulate(&encode_frame(&code, &payload));
    let w = read_wav("random_seed1.wav");
    assert_eq!(w.len(), x.len());
    let worst = x
        .iter()
        .zip(&w)
        .map(|(a, b)| ((a * 16384.0).round() - b * 32768.0).abs())
        .fold(0.0, f64::max);
    assert!(worst <= 1.0, "largest sample difference {} LSB", worst);
}

#[test]
fn annex_c_text_vectors() {
    let model = Model::v1();
    let text = std::fs::read_to_string(format!("{DATA}textmodel_v1_vectors.txt")).unwrap();
    let mut n = 0;
    let mut cur: HashMap<String, String> = HashMap::new();
    for line in text.lines().chain(std::iter::once("")) {
        if line.is_empty() {
            if cur.contains_key("body") {
                let t = json_str(&cur["text"]);
                let bits = encode_text(&t, &model).unwrap();
                assert_eq!(bits.len().to_string(), cur["bits"], "{}", t);
                let mut body = bits.clone();
                body.resize(480, 0);
                assert_eq!(to_hex(&bits_to_bytes(&body)), cur["body"]);
                assert_eq!(decode_bits(&body, &model, false), json_str(&cur["shown"]));
                n += 1;
            }
            cur.clear();
        } else if let Some((k, v)) = line.split_once(": ") {
            if !line.starts_with('#') {
                cur.insert(k.to_string(), v.to_string());
            }
        }
    }
    assert_eq!(n, 7);
}

#[test]
fn receiver_decodes_annex_d_slots() {
    let rx = Receiver::new();
    let cases = annex_d_cases();
    let want = |name: &str| {
        let c = cases.iter().find(|c| c["case"] == name).unwrap();
        bytes_to_bits(&from_hex(&c["payload"]).unwrap(), PAYLOAD_BITS)
    };
    for f in ["noisy_minus10dB.wav", "noisy_minus14dB.wav"] {
        let got = rx.receive(&read_wav(f));
        assert!(
            got.iter().any(|d| d.payload == want("random_seed1")),
            "{} not decoded",
            f
        );
        let d = &got[0];
        assert!(
            (d.freq_offset - 1.7).abs() < 0.5 && (d.start as i64 - 6000).abs() < 100,
            "{:?}",
            (d.start, d.freq_offset)
        );
    }
    // a clean frame padded to a slot
    let mut y = vec![0.0; 7000];
    y.extend(read_wav("text_clicked.wav"));
    y.resize(dispatch_core::SLOT_SAMPLES, 0.0);
    let got = rx.receive(&y);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].payload, want("text_clicked"));
    let model = Model::v1();
    let p = parse_payload(&got[0].payload).unwrap();
    assert_eq!(
        (p.sender.as_str(), p.dest.as_deref()),
        ("KQ4TGD", Some("W4ABC"))
    );
    assert_eq!(
        decode_bits(&p.body, &model, false),
        "Emergency power outage at the shelter. need fuel and water by 1400. ALL OK here."
    );
}
