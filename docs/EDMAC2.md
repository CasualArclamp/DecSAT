<!-- made by CasualArclamp -->
# EDMAC-2 receive support

The SCPC TPC receiver finds the EDMAC frame length automatically:

| Frame | User bits | Used by | Shown as |
|---|---|---|---|
| 1008 bits | 960 | EDMAC (21/20, 5 %) | EDMAC |
| 2928 bits | 2880 | EDMAC-2; EDMAC above 2048 kbit/s and on Rate 21/44 BPSK Turbo | EDMAC-2 |
| 3072 bits | 3024 | EDMAC on Rate 5/16 BPSK Turbo | EDMAC (3072-bit) |

Each frame has 48 overhead bits: a 12-bit sync word and 36 further bits.
The Comtech CDM-QX manual (chapter 10, p. 10-1) and the CDM-550T manual
(chapter 11, p. 11-1) give these lengths. The EDMAC demodulator and TPC
decoder are the same as before.

Comtech's application note "Modem Frame Types and Applications", Figure 1,
defines a 12-bit sync word, four 192-bit payload slots followed by 9-bit
overhead fields, and a final 2112-bit payload slot. In zero-based indexing,
the overhead fields start at 204, 405, 606 and 807. The long final slot is
contiguous.

The 3072-bit layout is an assumption: the same sync word and four short
slots, then a 2256-bit final slot. No 3072-bit recording was available.

A 2928-bit EDMAC frame and an EDMAC-2 frame have the same length. The
decoder identifies the on-air layout. It does not identify the modem model
or which framing menu option was selected.

Acquisition of the long frames requires four exactly spaced sync words in
either polarity. Its management fields may vary and are not used as fixed sync.
Legacy EDMAC keeps its existing fixed-field acquisition. As with any
short sync word, modem alignment is a framing hypothesis; successful FEC
decoding and HDLC FCS checks provide independent evidence.

TPC acquisition prefers the periodic unique-word candidate with the
fewest errors across orientations. A repeated idle codeword can otherwise
contain an earlier near-match at a consistently wrong offset.

## Scrambling and idle

The outer payload search still runs at the FEC information-frame boundary.
Inside EDMAC-2, a separate search tries the existing supported
descramblers at the EDMAC boundary, both polarities, differential decoding,
and additive sequences with or without clocks consumed by overhead bits.
The EDMAC-2 sequence measured from the supplied 347041 Bd recording is
also tried: `s[n] = s[n-9] XOR s[n-11]`, with first eleven bits
`01001001001` (249h). Its clock includes the sync word and overhead. This
wiring and preset were measured; they are not given in the cited manual.
Three valid HDLC FCS checks or a high proportion of consecutive idle flags
are required to select an automatic reading. These are candidate
descramblers. Other Comtech modes may use a different sequence.

The CDM-QX manual (p. 10-1) says that framed modes do not use the V.35
scrambler. They use a scrambler that starts at a known state at the start
of each frame. The measured sequence agrees with this. For 3072-bit frames
the decoder applies the same sequence for 3072 bits; this is not verified.

An arbitrary repeated payload is not automatically labelled HDLC idle.
Idle requires recovered HDLC flags (`0x7E`) with no packet bits between
them. Flags, consecutive idle flags, valid packets and bad FCS have
separate counters. Receiving flags does not increment the valid-packet
counter. Traffic arriving after idle continues through the HDLC decoder.
Without a packet whose FCS checks, the flags support an HDLC-style idle
interpretation; they do not prove which packet protocol the link carries.

## Live diagnostics and output

The modem card and CLI separate FEC frames/information throughput, modem
framing/throughput, and HDLC packets. Measured rates use signal time and
include idle bits. Acquisition and reacquisition temporarily affect them.
At 347041 QPSK symbols/s, the nominal TPC information rate is 520561.5 bit/s;
EDMAC-2 reserves 2880/2928 of it for user bits, approximately 512 kbit/s.

The ordinary **Record** file keeps its previous packed FEC-data format.
Record also writes `*-edmac-user-bits-*.bin`: one 0/1 byte per EDMAC user
bit, after overhead removal and polarity correction, **before** the inner
descrambler. It includes idle and unknown/scrambled user bits. It is a raw
diagnostic stream, not a PCAP. The card shows this file separately.
The additional status fields change the remote protocol to generation 4;
use matching client and server builds.

Replay an existing packed FEC information file:

```powershell
cargo run -p decsat-cli -- payload fec.bin --frame-bits 2223 --bit-rate 520561.5 --user-bits-out user.bits --inner-out decoded.bits --hdlc-out hdlc.txt
```

`--inner-out` contains decoded user bits once an inner reading is found;
`--user-bits-out` always contains the overhead-stripped bits. User bits are
written incrementally. The ordinary packed input is read in full by the
existing payload command.

Replay a QPSK symbol recording without running a demodulator:

```powershell
cargo run -p decsat-modem --example edmac2_symbols -- symbols.bin out/replay
```

The example validates the 0..3 labels, selects a label permutation by TPC
decoding evidence, and writes `fec.bin`, `user.bits` and `inner.bits`.
It needs only the modem crate and its dependencies, not the SDR/audio/GUI
libraries.

## Build and validation

Use the repository's documented Rust toolchain and initialize submodules:

```powershell
git submodule update --init --recursive
cargo test -p decsat-modem --lib
cargo check -p decsat-gui -p decsat-cli
```

Tests cover the independently constructed Comtech frame layout, phase and
polarity, arbitrary chunk boundaries, variable overhead, truncated/noisy
input, reacquisition after a bit slip, both additive clocks, and idle
followed by FCS-valid traffic, and the 3072-bit frame. Captures are kept outside the source tree.

## License

This implementation follows DecSAT's GPL-3.0-or-later license.
