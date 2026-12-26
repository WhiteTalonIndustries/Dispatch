<img src="packaging/icon/dispatch.svg" width="96" alt="Dispatch: a map pin sending radio waves">

# Dispatch (Rust)

Rust implementation of the Dispatch HF text mode (`../SPEC.md`).

| Crate | Licence | Contents |
|---|---|---|
| `crates/dispatch-core` | MIT | modem (GFSK modulator, sync search, drift tracking, carrier removal, noise blanker, three-pass decoder), LDPC codes, CRC, text codec v1 with the dictionary, identifiers, frames, short ALE frames and the ALE sender/responder state machines (spec 8). No dependencies, no I/O. |
| `crates/dispatch-cli` | MIT | `dispatch` command: encode to WAV, decode WAV, write conformance results |
| `crates/dispatch-app` | GPL-3.0-or-later | station engine (ALE procedure on 30 s UTC slots), multi-station simulator in virtual time, PTT through OS calls (serial RTS/DTR, CM108 HID), command line; binary `dispatch-sim`. No dependencies. |
| `crates/dispatch-ardop` | GPL-3.0-or-later | the ARDOP modem and link for Winlink calls, around the C core of ardopb (MIT, in `csrc`, with changes listed there). Building it needs a C compiler. |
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

## Manual

**[Read the manual online](https://whitetalonindustries.github.io/Dispatch/manual/)**. It covers the newest code on main, which can
be ahead of the latest release. Each package has its own copy in the `manual` folder: open
`manual/index.html` in a browser, no network needed. The source is in `docs/manual`.

## Reports on a TAK map

Reports heard on JS8 and Dispatch can appear as markers in ATAK or WinTAK. It is off until you turn
it on: "TAK map" in the Radio panel, or `/tak on` in the terminal version. TAK needs no plugin.

- **Reports** use JS8-Tactical's format, for example `#CHECKIN S:NEED L:EM83KX N:WATER FOR 4`. The
  Report menu (`/report`) starts one with your grid and the time. Tags: CHECKIN, SITREP, SPOT,
  SALUTE, POSREP, JAM, WX.
- **Where the marker goes:** the report's `L:` field (Maidenhead, MGRS or lat,lon), else the grid
  its sender last gave on the air since Dispatch was started. With neither, it is not sent. The
  marker shows its error radius: a 4-character grid is about 100 km either way, 6 characters about
  5 km, so set a 6-character grid in the Radio panel.
- **Where it is sent:** every TAK device on the local network (UDP multicast 239.2.3.1:6969), or one
  address with a UDP input, such as `192.168.1.20:4242`. TAK Server over TLS is not supported yet.
- Anyone can transmit under any callsign, and markers say so.

### Markers from TAK devices

"Show TAK devices' markers on my map" in the Radio panel (`/tak receive on` and `/tak list` in the
terminal version) puts what ATAK and WinTAK users share on Dispatch's own map: people, markers,
routes, circles and other drawings. It is off until you turn it on.

- Dispatch listens on UDP port 6969: to everyone's multicast (239.2.3.1), and to anything sent to
  this computer. TAK Server is not supported yet.
- What is received is only shown. It is never transmitted, sent on or saved, and goes when the
  sender deletes it, when it goes stale, or when Dispatch is closed.
- **Hazard zones**, such as those from the HAZ and Blast plugins, are drawn as the sender drew them.
  Dispatch doesn't work them out or check them, and a lost packet can leave one out: use the plugin
  itself for decisions about safety.
- TAK on a local network has no passwords. Anyone on it can send, move or delete these markers.

## Winlink e-mail

"Winlink" in the window's top bar (`/mail help` in the terminal version) is a Winlink mailbox built
into Dispatch: write, read and keep messages, and exchange them over the Internet or by radio.

- **Winlink hasn't approved Dispatch yet**, so its real servers refuse it. Tick "test server" (or
  `/mail test on`) to test with cms-z.winlink.org; don't count on mail sent there being delivered.
- It needs a Winlink account. The password is never sent as such: it answers the server's challenge.
  With "keep" it is saved, unencrypted, in `~/.dispatch/winlink/password`, readable by your user only.
- **By radio, ARDOP** is built in: it uses the radio, sound and keying Dispatch is set to. It listens
  first, and doesn't call on a busy frequency. The dial is 1.5 kHz below the centre of the signal.
- **By radio, Mercury**: Dispatch can also call through [Mercury](https://github.com/Rhizomatica/mercury), a separate HF modem program
  that must be running and set up for your radio (sound, keying). Dispatch talks to it over TCP
  (127.0.0.1:8300) and lets go of the radio meanwhile. Few Winlink gateways take Mercury calls.
- Messages are in `~/.dispatch/winlink`. They are not private on the air.

## SWL schedule

The clock button next to "Rec" (`/sched help` in the terminal version) records broadcasts at set
times (UTC) and then goes back to the mode and frequency you were on. Dispatch must be running, the
computer awake, and the radio on CAT, or already tuned. The list is in `~/.dispatch/swl-schedule.txt`.

## Map

"Map" in the window's top bar shows reports and stations heard. The base map
(coastlines, borders, states, cities) is built in and needs no network. It is from Natural Earth
(public domain; rebuild it with `crates/dispatch-gui/gen/basemap.py`). Drag to move, scroll to zoom,
click a mark to read it and address the station.

- **Large coloured dots** are reports; **white dots** are stations at the grid they gave on the air.
- **Diamonds** and outlines are from TAK devices, if you turned that on.
- **Hollow dots** ("Licence addresses", off at first) are US stations that gave no grid, at their FCC
  licence address. They are approximate, may be wrong, and are never sent to TAK.
- The circle around a chosen mark is how far off its position may be. Marks last as long as "Markers
  last" in the Radio panel's TAK map section, 24 hours to begin with, and are not kept after Dispatch
  is closed.
- **Search** (the box above the map) finds a callsign, a word in a report or map layer, a city, or a
  position given as a Maidenhead grid, MGRS or lat,lon.

### OpenStreetMap

Tick "OpenStreetMap" above the map for streets, towns and terrain names down to single houses. It is
off to begin with, and the built-in map still shows wherever a tile is missing.

- "Dark", next to it, shows the same map in dark colours, made by Dispatch.
- It uses the internet while the map is open, through the system's `curl`. The server sees which area
  you look at, and your internet address.
- Tiles seen are kept in `~/.dispatch/osm` (up to about 300 MB) and also show without a network. There
  is no button to save an area for later: the rules of OpenStreetMap's donated servers
  (operations.osmfoundation.org/policies/tiles) don't allow it, nor asking ahead. For full offline use,
  run a tile server of your own and put its address in `~/.dispatch/osm/server.txt`, such as
  `http://192.168.1.5/tiles/{z}/{x}/{y}.png`, then untick and tick the box.
- Map data © OpenStreetMap contributors, under the Open Database License
  (openstreetmap.org/copyright).

### Map layers

"Layers" adds KMZ and KML files on top of the base map. Drop a file on the window, or press the
button under "GhostMaps" to list the maps S2 Underground publishes and download the ones you want.

- Dispatch uses the internet for this only when you ask for the list or a map, through the system's
  `curl`. Layers are kept in `~/.dispatch/layers` and then work offline. They are never transmitted
  or sent to TAK.
- GhostMaps files are S2 Underground's, under CC BY-NC-SA 4.0 (not for commercial use), and are not
  part of Dispatch. They are that group's own assessments: check dates and sources.
- Points, lines, areas and PNG icons are shown. Linked files and pictures on other servers are not
  fetched. Areas are drawn as outlines, not filled: if the outline is faint, in the fill colour.
- Dispatch asks before it downloads a map over 25 MB. Such a map can take up to 1 GB of memory and
  some seconds to appear each time Dispatch starts. Downloads over 150 MB, and files over 1 GB
  unpacked, are refused.

"Update" fetches newer versions of the GhostMaps you have. Each download is checked against
GitHub's checksum before it is used.

### Flight restrictions (TFRs)

"TFRs..." above the map shows the FAA's Temporary Flight Restrictions (US). It is off until you tick
"Get TFRs from the FAA".

- Dispatch then asks tfr.faa.gov every 10 minutes. The last files received are kept in
  `~/.dispatch/tfr` and shown without a network; a list over 30 minutes old is marked OLD.
- Red is security and VIP, orange hazards, yellow air shows and sports, blue space operations, purple
  drones. Dim means not in effect now. Those with no outline in the FAA's data are only in the list.
- A failed or doubtful answer from the FAA removes nothing. A TFR that leaves the list is marked
  "perhaps cancelled" first. Times that can't be read are shown as active, with a warning.
- **Alerts:** a restriction that is new in the FAA's list and within 100 km of your grid is shown at
  the top of the window until you dismiss it, also with the map closed. "TFRs..." sets the distance or
  turns this off. One with no outline is shown too, as there is no telling where it is. There is no
  sound, which could go out over the radio. Dispatch must be running with TFRs switched on, and the
  FAA's list can be 10 minutes behind: no alert doesn't mean no restriction.
- **For awareness only, not for flight planning.** The NOTAM text, shown with each one, is the
  authority. Ground stops and airport closures are not included.

### Night light

"Night light" above the map gives, for your grid or the middle of the map: sunset, twilight and
sunrise, moonrise and moonset, how bright the night is, and which way moon shadows fall, for 14 nights
at a time. It is worked out on your computer without a network. It is an estimate for flat, open
ground; local times go by longitude and leave out daylight saving.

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
