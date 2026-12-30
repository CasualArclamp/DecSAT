# Add Inmarsat BGAN narrow forward bearer (F80T1Q4B) decoder

## Summary

This adds a new, self-contained decoder for the Inmarsat BGAN / Family SL
**narrow forward signalling bearer** (F80T1Q4B — 33.6 kBd QPSK, ETSI TS 102 744).
It takes an I/Q recording (or an already-demodulated symbol stream), locks the
frame, runs the FEC chain, reassembles CRC-valid Bearer Control PDUs, and
decodes the broadcast signalling they carry. It is selectable from the GUI
alongside the existing Inmarsat entries, with its own results card and exports.

## What it does

- **DSP / framing** — CFO removal, timing recovery, differential unique-word
  (L8) frame sync, per-frame derotation via UW + pilots.
- **FEC** — QPSK demap, turbo decode (16-state SRCC + S-interleaver), descramble;
  per-block coding-level detection across levels L1–L8.
- **Reassembly** — scans the decoded block stream for CRC-16/X.25-valid BCtPDUs.
- **Signalling decode** (ETSI TS 102 744-3-1, PER): BulletinBoard, SpotBeamMap,
  ReturnSchedule, StatusAckList, AVPList (with AVP names resolved from the ETSI
  parameter tables), SystemInfoIndex (full catalogue with versions).
- **GUI** — a `BganNarrow` decoder kind with a results card showing frame sync,
  block/PDU counts, decoded network identity (RNC, PLMN, spot beam), the
  return-channel frequencies, the signalling-SDU breakdown, the Bearer Control
  AVPs seen, and the System Information index. Exports: raw BCtPDU dump (for
  offline analysis), the spot-beam map as **GeoJSON** and as a labelled **SVG**.

## New files (crate `decsat-bgan`)

- `src/f80t1q.rs` — narrow-bearer constants, UW tables, frame sync, `decode_iq`.
- `src/f80t1q_fec.rs` — QPSK/CIPM parsing, turbo decode + descramble, level detect.
- `src/f80t1q_reasm.rs` — block stream → CRC-valid BCtPDUs.
- `src/bctpdu_per.rs` — BCtPDU/BCtSDU walk + payload decoders (BulletinBoard,
  SpotBeamMap, ReturnSchedule, StatusAckList, AVPList + AVP naming, SystemInfoIndex).
- `src/session_narrow.rs` — streaming `NarrowSession` / `NarrowView`.
- `examples/f80t1_symbols.rs` — CLI (`--fec auto`, `--stream`).

Plus the GUI/engine wiring (`DecoderKind::BganNarrow`, `VfoStatus` field, the
side-panel card, band-view label, survey bandwidth) and `apps/decsat-gui`'s
`narrow_card.rs`.

## Dependency note — ETSI Annex C tables (not included)

The FEC chain needs the per-bearer ETSI Annex C tables
(`F80T1Q<level>_4B_TCI.TXT` / `..._CIPM.TXT`). These are **copyright ETSI and are
not included in the repository**. The decoder loads them at runtime from the
path in `DECSAT_BGAN_ANNEX` (or the working directory); without them the card
says so and does not decode. Users must obtain the tables themselves from
ETSI TS 102 744-2-1.

## Validation

- `decsat-bgan`: 100+ unit tests pass, including the signalling decoders tested
  against vectors from a real capture.
- On a real capture (~1000 CRC-valid broadcast PDUs): spot-beam-map 713/713
  decoded exactly (23 beams, plausible EMEA coordinates), AVPList 599/599 walked
  exactly with every AVP resolved to a name, ReturnSchedule 937/937, SystemInfoIndex
  16/16 octets, StatusAckList all entries in range. Decoded network identity
  PLMN 901/11, beam type regional.

## References

ETSI TS 102 744-2-1 (physical layer), TS 102 744-3-1 (Bearer Control signalling /
BCtPDU), TS 102 744-3-3 (Bearer Connection layer).
