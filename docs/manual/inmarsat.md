<!-- made by CasualArclamp -->
# DecSAT manual: Inmarsat L band

This page describes the Inmarsat decoders: GMR-2+, Classic Aero and Inmarsat-C. [Back to the README](../../README.md).

## Inmarsat GMR-2+ (IsatPhone, L band)

The decoder is **Inmarsat GMR-2+** (`gmr2` on the command line). Put a
60 kHz VFO on one of the 50 kHz forward carriers around 1525–1559 MHz. Use
a carrier that pulses four times a second. This is a control carrier. It is
on for half of each 235 ms multiframe.

The decoder decodes:

- The **sync channel**: the colour codes of the spot beam (NCC, BCCC) and
  the TDMA frame number (T1, T2).
- The **broadcast System Information**:
  - SI3 (network MCC-MNC, location area, paging, access).
  - SI2 (neighbour beams).
  - SI9 (timing advance, epoch).
  - The GMR-2+ messages that are not in the GMR-2 specification. These are
    a 22-part beam map and two others, which the decoder shows raw.

The card gives the network and the location area, the Eb/N0, the beam, the
frame number, the blocks decoded and the messages seen. Hold the pointer on
the last line to see the messages. The constellation shows the OQPSK
carrier as four clusters. Traffic channels are encrypted (A5-GMR-2), and
DecSAT does not decode them. DecSAT does not decode the 200 kHz full-rate
carriers.

```bash
decsat decode gmr2_ch88.cf32 --decoder gmr2 --offset=980 --bandwidth 60000 --fast
```

## Inmarsat Classic Aero (L band)

The decoder is **Inmarsat Aero** (`aero` on the command line). Put a VFO on
a carrier of the aeronautical service around 1545 MHz. The decoder names
the channel and decodes it.

This is the receiver of [DecAero](https://github.com/CasualArclamp/DecAero)
(same author). It operates on the baseband of the VFO. DecAero stays the
application for these tasks:

- To monitor a full band.
- To follow calls automatically.
- To keep an aircraft list.

The decoder reads these channels:

- **P channel** (ground to aircraft: 600 and 1200 bit/s A-BPSK, 10500 bit/s
  A-QPSK). The decoder shows the signalling units in words: log-on, channel
  and voice assignments, and call announcements with the kind of call. It
  shows ACARS messages. It shows other user data in hex.
- **R and T channels** (aircraft to ground, in bursts). The decoder shows
  the same data. It also reads ADS-C position reports from the ACARS text
  of the aircraft.
- **C channel** (a telephone call). The decoder plays 8400 bit/s (AMBE)
  speech and 21000 bit/s speech through the audio output of the
  application. The 21000 bit/s speech uses the 9.6 kbit/s multipulse codec
  of ICAO Annex 10. The decoder shows the progress of the call in words.
  It names a 21000 bit/s fax or data call, but it does not decode it.
  To decode in silence, clear **play calls** in the settings of the VFO.
  The survey, `scan --decode` and `decode --fast` do not play calls.

The card is the same as the DVB card. It shows:

- The channel and the bit rate.
- The link margin. This is the Es/N0 above the point where the rate ½ code
  of the channel fails. The bar has a mark at that point.
- The demodulator, the frames, Viterbi, and the signal units or the voice.
- The log, with the newest line first.

**Record** writes one file for each VFO, `…_aero_{time}.jsonl`: one JSON
record a line. On the command line, `--out DIR` records. These fields are in
all the records:

| Field | Meaning |
|---|---|
| `record` | The kind of record: see the next table |
| `seconds` | Seconds of signal since the VFO started. The channel does not give the time of day |
| `channel`, `bit_rate` | `P`, `R/T` or `C`, and its bit/s |
| `direction` | `to_aircraft` (P), `from_aircraft` (R/T), or null (C) |
| `aes` | The aircraft: its 24-bit ICAO address in hex |
| `ges` | The ground station: its number in hex |
| `line` | The record in words, as in the log |

A field that is not known, or that does not apply, is null.

| `record` | What it is | Its fields |
|---|---|---|
| `acars` | An ACARS message, complete | `registration`, `label`, `label_name` (the common labels in words), `text`, `block_id`, `acknowledges_block`, `more_to_come` (the message continues in the next block), `mode`, `parity_ok`, `q_no`, `ref_no`, `cpdlc` and `ads_c` (see below). From an aircraft also `flight` |
| `signal_unit` | One signal unit with a good checksum | `type` (a number), `name`, `bytes` (hex, without the checksum), `fields` |
| `user_data` | User data that is not ACARS | `octets`, `bytes` |
| `burst` | An R or T burst | `burst` (`R` or `T`), `es_n0_db`, `pre_fec_ber`. R: `type`, `name`, `bytes`, `fields`. T: `units_good`, `units` |
| `note` | A remark of the receiver | `name`, `detail` |

`cpdlc` is a message between a controller and a pilot (FANS-1/A). It has
the `facility` (the data link address of the control centre), the `type`
(`AT1` message, `CR1` connect request, `CC1` connect confirm, `DR1`
disconnect request), `msg_id`, `reply_to_msg_id`, the `timestamp` (UTC) and
the `elements`. Each element has its number in the standard (`id`), its
`text` in words, and its `values`:

```json
"cpdlc": {
  "facility": "OAKODYA", "type": "AT1", "timestamp": "15:59:08", "msg_id": 9,
  "elements": [{
    "id": "uM117",
    "text": "CONTACT CZVR center 134.600 MHz",
    "values": {
      "frequency": { "frequency_vhf_mhz": 134.6 },
      "icao_unit_name": {
        "icao_facility_identification": { "icao_facility_designation": "CZVR" },
        "icao_facility_function": "center"
      }
    }
  }]
}
```

`ads_c` is about position reports. To an aircraft, its `groups` are what the
ground asks for: `report_every_s` (0 is one report, now), the data to
`include`, and `report_when` (off the route, out of an altitude range, at a
waypoint). From an aircraft, its `groups` are the report: position, speed,
weather, waypoints.

DecSAT puts a message of more than one ACARS block together, and gives it in
the record of the last block (`acars_blocks`). If `checksum_ok` is false, a
block was lost or damaged, and DecSAT does not decode the message.

The `fields` of a signal unit have units in their names (`frequency_mhz`,
`longitude_east_deg`, `power_change_db`). DecSAT fills them for voice
channel assignments, call announcements, call progress, data channel
frequencies, the satellite's identification, and the first unit of user
data. For the other types (for example `acknowledge` and `T channel
assignment`) `fields` is empty, and the `bytes` hold all that the unit says.

For example, to list the ACARS messages that have text:

```bash
jq -r 'select(.record=="acars" and .text!="") | [.seconds,.registration,.label,.text] | @tsv' dir/*_aero_*.jsonl
```

To list what controllers and pilots say to each other:

```bash
jq -r 'select(.cpdlc.elements) | [.cpdlc.timestamp,.registration,.cpdlc.facility,(.cpdlc.elements|map(.text)|join(". "))] | @tsv' dir/*_aero_*.jsonl
```

To list the aircraft positions (these come from R and T channels):

```bash
jq -c 'select(.ads_c and .direction=="from_aircraft") | {aes,flight,position:.ads_c.groups[0]}' dir/*_aero_*.jsonl
```

Make the VFO sufficiently wide:

- 4 kHz or more for the slow channels.
- Approximately 12 kHz for 10500 and 8400 bit/s.
- 25 kHz for 21000 bit/s.

A narrower VFO gives too few samples, and the card tells you. The decoder
logs voice assignments, but it does not follow them. You must put the VFO
for the call.

```
decsat decode aero_625000Sps.wav --decoder aero --offset -75600 --bandwidth 4000 --fast
```

### To find Aero channels

Identify names an Aero channel by itself. A click on its bracket, the
survey, or `scan --decode` runs the decoder on it. This command finds and
decodes all the Aero channels in a capture at the same time:

```
decsat scan capture.wav --decode --only aero --out dir
```

```
  #10  A-BPSK, Inmarsat Classic Aero P 1200 bit/s channel, the Aero decoder reads it (its signal units' checksums are good), 1.2 kS/s
```

The line pair that DecAero uses to find a carrier is not sufficient here:
other modem carriers near the Aero channels also have it. Thus Identify
gives the name only when the checksums of the signal units are good.

Identify does not name the R and T channels, because their bursts are
rare. For these, select the decoder by hand. DecSAT does not follow calls:
it names a C channel only if a carrier is there when you look.

## Inmarsat-C (STD-C, L band)

The decoder is **Inmarsat-C** (`stdc` on the command line). It reads the
forward carriers of Inmarsat-C, which go from shore to ship at about
1537–1545 MHz. Each carrier is 1200 Bd BPSK, about 2 kHz wide, in frames
of 8.64 s. There are two kinds of carrier, and the decoder reads both:

- The **NCS common channel** of an ocean region. It carries the
  signalling, the announcements of messages, and the EGC broadcasts
  (SafetyNET and FleetNET: navigational and weather warnings, distress
  relays). AOR-E's NCS is at 1541.450 MHz.
- The **TDM of each land earth station (LES)**. It carries the messages
  to ships. For example, LES 112 (Burum) is at 1539.505 MHz.

The ship-to-shore channels are on the 1.6 GHz uplink, and cannot be heard
from the ground. A message *from* a ship shows only when an LES sends it on
(as an e-mail reply or a confirmation, for example).

Put a VFO of 4–5 kHz on a carrier. The decoder finds the carrier in the VFO
by itself, so a tuning error of 1 kHz costs nothing. It needs at least
3 kS/s in the VFO. One VFO decodes one carrier. To have both the
announcements and the messages, put one VFO on the NCS and one on the TDM
of the LES: the VFOs share the announcements.

```bash
decsat decode les112_78125Sps.cf32 --decoder stdc --offset 0 --bandwidth 4000 --fast
```

### What the decoder decodes

- **Frames.** The unique word, the descrambler, the deinterleaver and the
  K = 7 rate ½ Viterbi decoder. Each frame has its number and its time of
  day from the carrier. The decoder puts the polarity of each row right, so
  a phase jump costs at most a part of a row.
- **Packets.** Every packet of the frame, each with its checksum (good,
  not sent, or bad), and in words: the Bulletin Board (the station, its
  name and ocean region), the Signalling Channels, the TDM and channel
  descriptors with their MHz, Announcements, Logical Channel Assignments,
  polls, acknowledgements, Message Data and EGC. A bad checksum does not
  end the frame. The Bulletin Board and the Signalling Channels repeat in
  every frame, so the log shows them only when they change.
- **Messages.** Message Data is put back together for each LES and
  logical channel, in packet order. Gaps are listed, not glued over. A
  packet sent twice is kept once. The Announcement on the NCS gives the
  number of packets and the length of the last one (in characters for
  ITA2), so the message closes when it is complete. Without an Announcement, a message closes after
  6 frames without a packet, and says that it does not know how many
  packets to expect.
- **EGC.** Single-header and double-header EGC are put back together.
  A repeat of a message that is already complete is dropped. A message
  that came with errors is completed from its repeat.
- **Content.** Each message is classified when it closes (see below).

At the end of a file or a live run, the messages that are still open are
shown as open, and they are recorded. Nothing is thrown away.

### What a message contains

Each message gets a label in the log, the card and the record. The
decoder tries these tests in turn:

| Label | What the decoder found |
|---|---|
| *zip archive*, *PDF document*, *PNG image*, *JPEG image*, *gzip* or *zlib stream, inflates to N bytes* | The signature of the file. A gzip or zlib stream counts only if it decompresses. The decoder classifies what comes out in its turn. |
| *IA5 text*, *IA5 text, odd parity* | 7-bit text. The decoder finds the parity of bit 7 for each message (none, odd or even), and counts the bytes with the wrong parity. Every character is kept. |
| *UTF-8 text*, *8-bit text (ISO 8859-1)* | 8-bit text. |
| *ITA2 text* | 5-bit teleprinter code. The decoder tries 40 ways to pack the bits and keeps the one that reads most like English. LES 112 and LES 21 send their ITA2 messages least significant bit first. A message that begins with an LES header and a date (`NL BURUM LES  5-DEC-2026 13:50:01`) is ITA2 even when its words are few. |
| *high entropy, likely encrypted or compressed* | The bytes are as random as random bytes of the same length. The decoder compares the entropy with that of random bytes, which is less than 8 bits a byte for a short message. A header that one LES repeats (three times, or known, as LES 104's `45 30 10 00`) is taken off first. The decoder cannot know that a message is encrypted, so it never says more than *likely*. |
| *binary, fixed header …*, *binary* | Bytes that are not text and not random, with or without a header that repeats. |

Base64 in a text message is decoded and classified, and the result is
added to the evidence. The announced presentation code is shown, but it is
not trusted: the bytes decide.

Each label has a confidence (high, medium or low) and its evidence in
words, for example *"entropy 3.62 bits a byte over 16 bytes, 99 % of
random bytes' (3.66)"*. The raw bytes are always kept in the record. The
text is never the only copy.

The decoder does not read the binary formats of distress alerts and
position reports. No specification of them is public.

### The card

The card shows:

- The station (*NCS 144* or *LES 112*), big, with its Es/N0 and a bar. A
  frame stops decoding whole near 3 dB.
- The name of the station and its ocean region, from the Bulletin Board.
- The frame number and its time (UTC, from the carrier, not from the PC).
- The frames found and missed, the packets with good, unchecked and bad
  checksums, and the channel's bit error rate and phase jumps.
- The packet types seen, with how many of each.
- The messages: how many, how many complete, how many EGC, how many
  open. Then the newest five, with their labels. Hover on a message to see
  its text.
- The newest packets in words.

**Record** writes two files for each VFO:

- `…_stdc_{time}.frm`: the decoded frames, 640 bytes each, in SatDump's
  layout.
- `…_stdc_{time}.jsonl`: one JSON record a line, for each packet and each
  message. A packet record has the frame's number and time, the packet's
  type, checksum, bytes in hex and fields. A message record has the
  station and channel, the packets, the gaps, the bytes in hex, the text,
  and the `content` entry (`kind`, `confidence`, `evidence`).

On the command line, `--out DIR` records. For example, to list the
messages and their labels:

```bash
jq -r 'select(.record=="message") | .line' dir/*_stdc_*.jsonl
```

### Finding the carriers

Identify names an Inmarsat-C carrier by its unique word at 1200 Bd. A
carrier that it cannot name at once gets a second look after 6 s of
signal, so the name comes after about 8 s. A claim of the carrier, the
survey, or `scan --decode` runs the decoder on it. `decsat scan` finds and decodes every Inmarsat-C carrier in
a capture, all at the same time:

```bash
decsat scan capture.raw --format cu8 --rate 2400000 --decode --only stdc --out dir
```

On a 12-minute capture of AOR-E at 2.4 MS/s, the scan names the NCS and
15 LES TDMs, and decodes them all at once. Its report (shortened):

```
identifying…
  #8  BPSK, Inmarsat-C (STD-C) TDM, the STD-C decoder reads it (unique word: 31 of 31 rows' changes), 1.2 kS/s α 0.35
  #22  BPSK, Inmarsat-C (STD-C) TDM, the STD-C decoder reads it (unique word: 31 of 31 rows' changes), 1.2 kS/s α 0.35
…
#### #8  -904.3 kHz  Inmarsat-C (STD-C) 1200 Bd TDM → frames (1.2 kS/s)
== LES TDM 104 Vizada-Telenor, Norway · 82 frames · last 733 at 01:45:33.12 UTC
Inmarsat-C: 82 frames (0 missed), carrier +113.8 Hz, Es/N0 8.8 dB · last frame 733 (01:45:33.12 UTC), channel BER 0.00 % · 0 phase jumps in all · carrier found 1 time(s)
  packets: 466 good, 0 without checksum, 0 bad · Signalling Channel 328, Bulletin Board 82, Logical Channel Clear 16, …
  messages: 4 (4 whole, 0 EGC, 0 EGC repeats dropped), 0 still open
…
#### #22  +950.5 kHz  Inmarsat-C (STD-C) 1200 Bd TDM → frames (1.2 kS/s)
== NCS 144 · 82 frames · last 733 at 01:45:33.12 UTC
  packets: 252 good, 0 without checksum, 0 bad · Signalling Channel 82, Bulletin Board 82, Login Acknowledgement 32, …
  messages: 2 (2 whole, 2 EGC, 0 EGC repeats dropped), 0 still open
```

The messages, with `jq` as above:

```
EGC message 26617 · SafetyNET, NAVAREA/METAREA warning, MET forecast or piracy warning · safety · 4 packet(s), 441 bytes · complete · IA5 text, odd parity: "GALE WARNING ON METAREA 3 …
Message · LES 104 channel 250 · to MES 4xxxxxx · reference 0 · message performance verification · presentation 7 · 1 packet(s), 64 bytes · complete · IA5 text: "abcdefghijklmnopqrstuvwxyz1234567890ABC…
Message · LES 104 channel 1 · to MES 4xxxxxx · reference 5xxxxx · store and forward · presentation 7 · 1 packet(s), 20 bytes · complete · high entropy, likely encrypted or compressed (16-byte body, fixed header 45 30 10 00)
```

A carrier that is the same as one above it in the list (two peaks of one
carrier) is decoded once.

From a file, the scan reads the whole capture for its list of carriers,
so it also finds a carrier that is on for only part of it: an LES TDM
comes and goes (LES 105 was on for 160 s of those 12 minutes). Identify
then listens to such a carrier where it was on.

### Live, with an RTL-SDR

An RTL-SDR Blog V3 with an L-band patch antenna and an LNA on its bias tee
is enough. Serve it with `rtl_tcp` (`-T` powers the bias tee). Tune about
50 kHz from the carrier, so that the carrier is not on the spur at the
centre:

```bash
rtl_tcp -a 127.0.0.1 -p 1234 -T -f 1539455600 -s 1024000 -g 40
decsat decode --net tcp://127.0.0.1:1234 --rate 1024000 --decoder stdc --offset 50000 --bandwidth 4000 --out dir
```

### Compared with SatDump

SatDump also decodes these carriers. DecSAT's decoder was written because
SatDump loses data in some places, which DecSAT does not:

- SatDump decides that a message is binary by looking for some control
  characters, or a `$`. DecSAT classifies the bytes, as above.
- In a message it takes for binary, SatDump changes bytes from 0x80 up
  into spaces, so about half of each ITA2 or binary message is lost. In
  text it shows a `$` as a space.
- SatDump loses the messages that are open at the end of a stream.
- One bad checksum ends SatDump's frame.
- SatDump's times come from the clock of the PC.

### Legal note

The LES TDMs carry private messages to ships. The EGC broadcasts are
public, but in many countries it is an offence to use or disclose the
contents of private radio messages (in the US, 47 U.S.C. §605; in the UK, the Wireless Telegraphy Act 2006). Find out what the law
in your country allows.
