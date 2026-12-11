# dispatch-modes

Other HF modes for the Dispatch station (GPL-3.0-or-later, no dependencies beyond
`dispatch-core`): encode and decode RTTY, FT8 and JS8, to work them from the same application and
to recognise them as interference to Dispatch (SPEC.md 9.2).

| Mode | Encode | Decode | Checked against |
|---|---|---|---|
| RTTY 45.45 Bd, 170 Hz, ITA2 (US) | yes | yes, finds the signal | round trips at 0 dB SNR, tuning error |
| FT8 (WSJT-X 77-bit messages) | yes | yes, 3 passes with signal subtraction | 27 on-air recordings: 283 of WSJT-X's 362 decodes (78%), all identical; live on 40 m |
| JS8 normal (JS8Call frames) | yes | yes | live JS8Call traffic (24 Nov 2026): heartbeat replies, directed commands and dictionary-compressed text |

## Sources

- FT8 code tables and message packing follow ft8_lib by Karlis Goba (MIT, see
  `LICENSE-ft8_lib`); `gen/ft8_tables.py` regenerates `src/ft8/tables.rs` from its
  `ft8/constants.c`. The LDPC tables are checked by encoding: every codeword satisfies all 83
  parity checks of the decoder's tables.
- JS8 tables, frame formats and the JSC word dictionary come from JS8Call by Jordan Sherer KN4CRD
  and contributors (GPL-3.0-or-later); `gen/js8_tables.py` regenerates `src/js8/tables.rs` and
  `data/jsc_list.txt` (262,144 words, loaded on first use) from the JS8Call source.

Regenerate (reads the reference sources only):

    python3 -I gen/ft8_tables.py FT8_LIB/ft8/constants.c src/ft8/tables.rs
    python3 -I gen/js8_tables.py JS8CALL_DIR src/js8/tables.rs data/jsc_list.txt

## Recordings test

    DISPATCH_FT8_WAVS=<ft8_lib>/test/wav cargo test --release -p dispatch-modes --test ft8_recordings -- --nocapture

`run_all.py` does this from `ref/ft8_lib.zip` when it is present.

## Limits

- FT8: no a-priori or ordered-statistics decoding, so the weakest signals WSJT-X finds are
  missed; SNR estimates are approximate (a few dB high on strong signals). DXpedition, contest
  and EU VHF message types decode to a type tag.
- JS8: normal speed only. Messages are built in the usual
  shapes (CQ, heartbeat, directed command, directed or identified free text); relays, compound
  callsigns as the sender and stored-message commands are not built, though they decode.
- RTTY: a character that straddles two live 10 s blocks can be lost.
