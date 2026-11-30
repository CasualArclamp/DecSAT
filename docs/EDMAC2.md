# EDMAC-2 receive support

The SCPC TPC receiver automatically distinguishes legacy EDMAC (1008 bits,
960 user bits) from EDMAC-2 (2928 bits, 2880 user bits). No new QPSK
demodulator or GNU Radio flowgraph is required.

Comtech's [Modem Frame Types and Applications, Figure 1](https://www.comtechefdata.com/files/appnotes-pdf/Modem%20Frame%20Types%20and%20Applications.pdf)
defines a 12-bit sync word, four 192-bit payload slots followed by 9-bit
overhead fields, and a final 2112-bit payload slot. In zero-based indexing,
the overhead fields start at 204, 405, 606 and 807. The long final slot is
contiguous. The 3072-bit BPSK variant is not implemented.

Some legacy EDMAC configurations also use a 2928-bit frame, as the
[CDM-625A manual](https://www.comtechefdata.com/files/mn-cdm-625a_4_10-8-18.pdf)
describes. The decoder identifies the on-air layout. It does not establish
the modem model or which framing menu option was selected.

EDMAC-2 acquisition requires four exactly spaced sync words in either
polarity. Its management fields may vary and are not used as fixed sync.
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

On MSVC Windows, an inherited `CMAKE_GENERATOR=MinGW Makefiles` conflicts
with the native audio dependencies. Select `Visual Studio 17 2022` in that
shell and use a fresh Cargo target directory if needed.

Tests cover the independently constructed Comtech frame layout, phase and
polarity, arbitrary chunk boundaries, variable overhead, truncated/noisy
input, reacquisition after a bit slip, both additive clocks, and idle
followed by FCS-valid traffic. Captures are kept outside the source tree.

## License

This implementation follows DecSAT's GPL-3.0-or-later license.
