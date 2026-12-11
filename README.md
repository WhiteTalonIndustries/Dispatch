# Dispatch (Rust)

Rust implementation of the Dispatch HF text mode (`../SPEC.md`).

| Crate | Licence | Contents |
|---|---|---|
| `crates/dispatch-core` | MIT | modem (GFSK modulator, sync search, drift tracking, carrier removal, noise blanker, three-pass decoder), LDPC codes, CRC, text codec v1 with the dictionary, identifiers, frames, short ALE frames and the ALE sender/responder state machines (spec 8). No dependencies, no I/O. |
| `crates/dispatch-cli` | MIT | `dispatch` command: encode to WAV, decode WAV, write conformance results |
| `crates/dispatch-app` | GPL-3.0-or-later | station engine (ALE procedure on 30 s UTC slots), multi-station simulator in virtual time, PTT through OS calls (serial RTS/DTR, CM108 HID), command line; binary `dispatch-sim`. No dependencies. |
| `crates/dispatch-modes` | GPL-3.0-or-later | RTTY, CW, FT8, FT4 and JS8 encode/decode (FT8/FT4 tables from ft8_lib, MIT; JS8 from JS8Call, GPL). No dependencies. |
| `crates/dispatch-radio` | GPL-3.0-or-later | `dispatch-station`: the station on a Digirig Mobile (PTT on serial RTS), Digirig Lite (PTT on CM108 GPIO3) or VOX. Audio via cpal, its only third-party crate, so it is built on its own; see its README. |
| GUI (planned) | GPL-3.0-or-later | click palette, waterfall, optional FT8/JS8/RTTY decoders |

The core must never depend on GPL code (spec 1.6).

## Build (macOS)

Install Rust once:

    brew install rustup
    rustup-init -y
    source "$HOME/.cargo/env"

Then, from this folder:

    cargo test --release            # unit tests, Annex C/D/F vectors, receiver on the Annex D slots,
                                    # ALE exchange through noise at sample level
    cargo build --release           # binaries: target/release/dispatch, target/release/dispatch-sim
    cargo build --release --manifest-path crates/dispatch-radio/Cargo.toml   # dispatch-station

## Use

    target/release/dispatch encode --from KQ4TGD --to W4ABC --text "All OK here" slot.wav
    target/release/dispatch decode slot.wav
    target/release/dispatch results <conformance dir> results.txt

`decode` accepts 16-bit WAV at 12 kHz or 48 kHz (decimated by 4), for example recordings from
`tools/digirig_measure.py`.

Simulated two-station exchange (no radio):

    target/release/dispatch-sim sim --snr -14 --channel moderate

Other modes from WAV files:

    target/release/dispatch-sim modes encode ft8 --text "CQ KQ4TGD FM16" --freq 1234 ft8.wav
    target/release/dispatch-sim modes decode ft8 ft8.wav

On the air: `crates/dispatch-radio/README.md`.

## Conformance

    python3 ../tools/conformance.py generate /tmp/cf          # or: pipx run ../tools/conformance.py ...
    target/release/dispatch results /tmp/cf /tmp/rust.txt
    python3 ../tools/conformance.py check /tmp/cf /tmp/rust.txt

## Status

- Bit-exact with Annex C (text codec) and Annex D (payload, CRC, LDPC, interleaver, tones).
- Modulator output is within 1 LSB of the Annex D reference WAV.
- Receiver decodes the Annex D noisy slots; full conformance results: see SPEC.md 10.4.
- Short ALE frame bit-exact with Annex F; modulator within 1 LSB of its WAV.
- ALE procedure (`ale::Sender`, `ale::Responder`) with soft combining of repeated parts
  (`Receiver::observe`, `Receiver::decode_llr`); whole exchanges tested at sample level.
- Delivery statistics of the procedure (slow, see SPEC.md 8.9):

      DISPATCH_ALE_SNRS=-16,-17,-18 DISPATCH_ALE_N=24 \
        cargo test --release --test ale -- --ignored --nocapture ale_sample_level_sweep

- Python only: the conformance generator and the simulators.
