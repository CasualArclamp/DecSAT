<!-- made by CasualArclamp -->
# Descramblers after the FEC

A coded modem (TPC 2964, Comtech TPC 7/8, FastLink, Viterbi) sends its
user data through a scrambler before the encoder. After the FEC, DecSAT
must undo that scrambler before it can find the framing (HDLC, MPEG-TS,
E1, EDMAC and others). The modem does not signal its scrambler.

## The search (default)

DecSAT tries these descramblers on the first frames of data. It tries each
one with and without differential decoding:

- None.
- Self-synchronising (multiplicative): taps (2,3,9,12), (3,9,10,12),
  ITU-T V.35 (3,20) and V.29/V.27 (18,23).
- Additive (2,3,9,12) with preset 475h, restarted at each frame:
  Fibonacci in 8 wirings, and Galois with the preset in each bit order.
- The **phase search**: additive registers restarted at each frame, at any
  phase.

The framers then check each result. DecSAT keeps the descrambler that frames
the most data. The side panel and `decsat decode` show it, for example
*"HDLC (FCS-16), additive (2,3,9,12)/475h Galois, restarted every frame"*.

### The phase search

For a primitive polynomial, each wiring of the register gives a cyclic
shift of one m-sequence. This is true for Fibonacci and Galois wirings,
both outputs, both preset bit orders and any start offset. Thus the phase
alone identifies the sequence, if the register restarts at each frame.

The search tries each phase of these registers, and of their mirrors:

| Taps (Fibonacci stages) | Period | Use |
|---|---|---|
| 2, 3, 9, 12 | 4095 | RCV-20x / IESS-315 TPC modems |
| 4, 7 | 127 | IEEE 802.11 |
| 5, 9 | 511 | ITU-T O.153 test pattern |
| 7, 10 | 1023 | ITU-T O.152 test pattern |
| 9, 11 | 2047 | ITU-T O.152 test pattern |

For each phase, the search counts HDLC flags, runs of six ones and bits
that repeat every 8 bits. It compares each count with the median of all
phases. A phase that is 7 or more spreads (MAD) away goes to the framers.
The search looks at 16 384 bits and takes about 50 ms.

The search needs structure in the data: idle flags, idle fill, or HDLC
traffic. Data that looks random (MPEG-TS, compressed EDMAC traffic) gives
no phase. For such data, set the descrambler.

## Set the descrambler

Type the descrambler in the **Descrambler** field of the VFO (TPC, CDM,
FastLink and Viterbi decoders). In the CLI, use `--descrambler` with
`decsat decode` or `decsat payload`. Empty or `auto` starts the search.

| Text | Descrambler |
|---|---|
| `none` | No descrambler |
| `v35` | ITU-T V.35, self-synchronising, taps 3, 20 |
| `v35-guard` | V.35 with its adverse-state guard (see below) |
| `mult:TAPS` | Self-synchronising, for example `mult:18,23` |
| `add:TAPS:INIT[:OPTION…]` | Additive, for example `add:12,9,3,2:0x475:reset=2223` |

Write taps in any order, with commas between them. DecSAT ignores a tap 0
(the constant term of a polynomial). Write the preset in hex (`0x475` or
`475h`) or in decimal.

Additive options:

| Option | Meaning |
|---|---|
| `fib` / `galois` | Register wiring |
| `out=fb` / `out=last` | Fibonacci output: the feedback bit or the last stage |
| `init=msb` / `init=lsb` | The preset bit order |
| `reset=frame` | Restart at each modem frame (default) |
| `reset=N` | Restart at each frame and after each N bits |
| `reset=never` | Do not restart |
| `skip=N` | Drop N sequence bits after each restart |
| `inv` / `noinv` | Invert the sequence (default: not inverted) |

DecSAT tries each wiring, output and preset order that the text does not
give, and keeps the one that frames. The text
`add:12,9,3,2:0x0475:reset=2223` thus tries 6 registers. When the text
gives all options, DecSAT also writes the descrambled data to the `.bin`
file before it finds the framing.

## V.35 adverse-state guard

The V.35 scrambler has a counter that stops a short period on the line.
DecSAT uses the description in the Comtech SDR-54A manual (section 6.2).
The counter clears when the bits 1 and 9 places back differ. At 31 the
counter inverts one bit. No test compares the exact timing with the ITU-T
text or a live carrier. Thus the search does not try it. Use `v35-guard`
to try it.

## What is verified

- Unit tests: round trips for each type, known vectors, and the
  phase search on scrambled HDLC data, idle and busy.
- The (2,3,9,12)/475h wirings agree with the TPC 2964 code of DecSAT.
- No recording of the carriers in issue #103 was available. No test
  verifies the new descramblers on a live 8PSK CDM-570L carrier.
