# dispatch-station

The Dispatch station on a real radio, with the ALE procedure of SPEC.md section 8.
GPL-3.0-or-later. The station logic, the simulator and PTT are in `../dispatch-app` and are
tested without hardware; this crate adds audio through `cpal`, its only third-party crate.

| `--rig` | Interface | Audio | PTT |
|---|---|---|---|
| `digirig-mobile` | Digirig Mobile | CM108 USB audio | RTS on its CP2102 serial port (`/dev/cu.usbserial-*`, `/dev/cu.SLAB_USBtoUART`, `/dev/ttyUSB*`, `COMn`) |
| `digirig-lite` | Digirig Lite | CM108 USB audio | CM108 GPIO3 by USB HID, as Direwolf and Hamlib (macOS, Linux; not yet Windows) |
| `vox` | any 48 kHz card | that card | none: the radio's VOX |

Without `--rig` the station picks Mobile if a USB serial port is present, else Lite if a C-Media
HID device is present, else VOX, and says which it chose.

## Build (macOS)

From `dispatch/`:

    cargo build --release --manifest-path crates/dispatch-radio/Cargo.toml

The first build downloads `cpal` (and its CoreAudio bindings) from crates.io. The binary is
`crates/dispatch-radio/target/release/dispatch-station`. Below, `ds` stands for that path:

    alias ds=$PWD/crates/dispatch-radio/target/release/dispatch-station

Run it from Terminal (not over SSH): macOS only gives microphone access to apps the user has
allowed, and an SSH session gets silence (SPEC.md 9.7). The first run asks for permission.

Keep the clock on time: System Settings > General > Date & Time > Set time automatically.
Stations must agree on UTC within 0.5 s (SPEC.md 8.1).

## Set up the Digirig

    ds devices                 # audio devices, USB serial ports, CM108 HID, detected rig
    ds levels                  # receive level once a second: aim for about -30 dBFS of band noise
    ds tone --rig digirig-mobile --seconds 5   # keys the radio with a 1250 Hz tone: set drive
                                               # for no ALC action (or --rig digirig-lite)

Defaults: the first audio device with "USB" in its name, -10 dBFS transmit level, RTS for the
Mobile. Change them with `--input`, `--output`, `--ptt PORT`, `--ptt-line rts|dtr`,
`--tx-dbfs DB`. On Linux the Lite needs write access to its `/dev/hidraw*` (a udev rule for
vendor 0d8c, as for Direwolf) and the Mobile to `/dev/ttyUSB*` (the dialout group).

Opening a serial port can briefly assert RTS on some systems; the station releases it at once.
Radio: USB (upper sideband) data mode, the signal sits 1000-1500 Hz in the audio passband; speech
processor off; a filter of at least 600 Hz centred on 1250 Hz, or the normal SSB filter.

Ctrl-C always releases PTT.

## First on-air test (two stations)

Both stations on the same dial frequency, USB, clocks set automatically.

Receiving station (answers automatically, short frames only, under 500 Hz):

    ds listen --me W1AW --answer --rig digirig-lite

Sending station (the operator starts the call; DATA frames are 500 Hz wide):

    ds send --me KQ4TGD --to W1AW --text "TEST FROM KQ4TGD, PLEASE ACK" --rig digirig-mobile

The sender listens for two clear slots (1 minute), then CALLs in the first half of a 30 s slot;
the receiver answers RESP in the second half; DATA parts follow one per slot; POLL/ACK; TERM.
Both print every frame with UTC time and SNR. `listen` without `--answer` only monitors.

## On-air check without a second station

    ds bulletin --me KQ4TGD --text "TEST DE KQ4TGD"

sends one unaddressed DATA frame twice, in consecutive 30 s slots (after two clear slots), with
the callsign in every frame. Watch it on a WebSDR or KiwiSDR tuned to the same dial frequency,
USB: about 500 Hz wide, 1000-1500 Hz above the dial. Record the SDR's audio (any sample rate)
and decode it:

    ds modes decode dispatch recording.wav            # --shift HZ if the SDR is tuned off

## Band presets and CAT (FT-857/FT-897)

    ds bands                       # FT8, JS8, RTTY and Dispatch dial frequencies
    ds tune ft8 20m                # set the radio by CAT: 14.074 MHz, DIG mode
    ds monitor js8 --band 40m      # tune, then decode

CAT goes through the Digirig Mobile's serial port (the same port as PTT). Set the radio's menu
019 CAT RATE to match `--cat-baud` (default 4800), and menu 038 DIG MODE to USER-U. The Dispatch
calling frequencies are 7.084 and 14.084 MHz dial (SPEC.md 8.12).

## Other modes (receive)

    ds monitor ft8        # decodes every 15 s UTC slot (tune to an FT8 frequency, USB)
    ds monitor js8
    ds monitor rtty       # finds the signal; --freq HZ or --lsb (2125/2295 Hz) to fix it

Recordings for later decoding (one file per 15 s UTC slot, 12 kHz):

    ds record --count 8 ~/Desktop/mfsk64/recordings/ft8
    ds modes decode ft8 ~/Desktop/mfsk64/recordings/ft8/*.wav

`ds modes encode|decode ...` works on WAV files (see `ds help`). Transmitting FT8, JS8 and RTTY
from the station is not wired up yet.

## Terminal version (`dispatch-tui`, macOS and Linux)

The same station as the window (`dispatch-gui`), in a terminal: waterfall, decodes, the four
modes, the message store and automatic operation, with the window's settings
(`~/.dispatch/gui.conf`), log (`ALL.TXT`) and messages (`inbox.txt`). Built with the rest:

    alias dt=$PWD/crates/dispatch-radio/target/release/dispatch-tui
    dt                          # starts receiving if your callsign is set
    dt --replay ~/Desktop/mfsk64/recordings/js8     # without a radio

Type a message and press Enter to send it. Commands start with `/` (`/help` lists them): `/js8`,
`/band 20m`, `/tx 1200`, `/cq`, `/r 3` (answer line 3), `/auto on`, `/beacon 15`, `/inbox`,
`/quit`. Tab changes mode, Up/Down select a line and Enter on an empty prompt answers it, Ctrl-X
halts transmitting, Ctrl-C quits. A bell rings when something for you arrives. Messages from the
radio layer go to `~/.dispatch/tui.log`. Use a terminal with 256 colours (Terminal, iTerm2) at
least 80 columns wide.

## Without a radio

    ds sim --snr -14 --channel moderate          # two stations in virtual time
    cargo run --release -p dispatch-app --bin dispatch-sim -- sim --snr -17
    cargo run --release -p dispatch-app --example timing   # decoder speed vs the slot budget

## Notes

- The amateur profile identifies by the callsign in every frame (SPEC.md 2.1). The business
  profile's Morse identification (SPEC.md 2.10) is not in this version; do not use `--business`
  on air yet.
- Automatic operation in `dispatch-gui` and `dispatch-tui` (SPEC.md 8.13, 8.14) is off by
  default. Answers to queries may run unattended; beacons, FT8 auto-sequencing and forwarding
  held Dispatch messages start transmissions and need you present.
- Automatic replies (`--answer`) are short frames under 500 Hz, which SPEC.md 2.6 and 8.6 allow
  outside the automatic-control segments; the sending station must be under local or remote
  control.
- If a log line says a transmission was late, the computer was too slow to decode a window in
  time; `timing` shows the margin.
